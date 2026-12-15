// Pure multi-leg strategy and IV-surface helpers for the options workspace.
//
// The strategy builder is an analysis tool: the ledger/engine still accepts
// single-leg orders, so these helpers never claim an atomic combo order. They
// turn chain rows into legs, payoff points, breakevens and normalized surface
// series that the React views and unit tests share.

import type { OptionChainRow, OptionSide } from "./options";

export type OptionStrategyPreset =
  | "long_call"
  | "long_put"
  | "bull_call_spread"
  | "bear_put_spread"
  | "long_straddle"
  | "long_strangle"
  | "iron_condor";

export interface StrategyPresetInfo {
  id: OptionStrategyPreset;
  label: string;
  hint: string;
}

export const STRATEGY_PRESETS: readonly StrategyPresetInfo[] = [
  { id: "long_call", label: "Long call", hint: "buy the ATM call" },
  { id: "long_put", label: "Long put", hint: "buy the ATM put" },
  { id: "bull_call_spread", label: "Bull call spread", hint: "buy ATM call / sell next call" },
  { id: "bear_put_spread", label: "Bear put spread", hint: "buy ATM put / sell next put" },
  { id: "long_straddle", label: "Straddle", hint: "buy ATM call and put" },
  { id: "long_strangle", label: "Strangle", hint: "buy OTM call and put" },
  { id: "iron_condor", label: "Iron condor", hint: "sell two wings, buy further wings" },
];

export interface StrategyLeg {
  contract: number;
  symbol: string;
  right: "call" | "put";
  strike: number;
  expiryTs: number;
  side: OptionSide;
  quantity: number;
  /** Entry premium per share captured when the leg was added. */
  premium: number;
}

export interface StrategySummary {
  /** Signed cash flow: positive is a net debit, negative is a net credit. */
  netPremium: number;
  /** Magnitude of the maximum profit; `Infinity` means unbounded. */
  maxProfit: number;
  /** Magnitude of the maximum loss; `Infinity` means unbounded. */
  maxLoss: number;
  breakevens: number[];
}

function numberValue(value: string | number | null | undefined): number {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : Number.NaN;
}

function legSign(side: OptionSide): number {
  return side === "Buy" ? 1 : -1;
}

export function optionLegFromRow(
  row: OptionChainRow,
  side: OptionSide,
  quantity = 1,
): StrategyLeg {
  const mark = numberValue(row.mark);
  const last = numberValue(row.last);
  const bid = numberValue(row.bid);
  const ask = numberValue(row.ask);
  const premium =
    mark > 0
      ? mark
      : last > 0
        ? last
        : bid > 0 && ask > 0
          ? (bid + ask) / 2
          : 0;
  return {
    contract: row.contract,
    symbol: row.symbol,
    right: row.option_side === "CALL" ? "call" : "put",
    strike: numberValue(row.strike),
    expiryTs: row.expiryTs,
    side,
    quantity: Math.max(0, quantity),
    premium,
  };
}

/** Payoff of a leg set at one expiry spot, in quote currency. */
export function strategyPayoffAtExpiry(
  legs: readonly StrategyLeg[],
  spot: number,
  multiplier = 100,
): number {
  if (!Number.isFinite(spot) || spot < 0) return 0;
  const scale = Math.max(1, multiplier);
  let value = 0;
  for (const leg of legs) {
    if (!(leg.quantity > 0) || !Number.isFinite(leg.strike)) continue;
    const intrinsic =
      leg.right === "call"
        ? Math.max(spot - leg.strike, 0)
        : Math.max(leg.strike - spot, 0);
    value += legSign(leg.side) * leg.quantity * scale * (intrinsic - leg.premium);
  }
  return value;
}

function strikeValues(legs: readonly StrategyLeg[]): number[] {
  return [...new Set(legs.map((leg) => leg.strike).filter((value) => Number.isFinite(value)))]
    .sort((left, right) => left - right);
}

/** Piecewise-linear payoff summary; sampled at every strike and both tails. */
export function summarizeStrategy(
  legs: readonly StrategyLeg[],
  multiplier = 100,
): StrategySummary {
  const active = legs.filter((leg) => leg.quantity > 0 && Number.isFinite(leg.strike));
  if (active.length === 0) {
    return { netPremium: 0, maxProfit: 0, maxLoss: 0, breakevens: [] };
  }
  const strikes = strikeValues(active);
  const high = Math.max(...strikes, 1) * 2 + 1;
  const spots = [0, ...strikes, high];
  const points = spots.map((spot) => ({
    spot,
    value: strategyPayoffAtExpiry(active, spot, multiplier),
  }));
  const netPremium = active.reduce(
    (sum, leg) => sum + legSign(leg.side) * leg.quantity * leg.premium * Math.max(1, multiplier),
    0,
  );
  // Calls are the only legs with a non-zero slope as spot approaches
  // infinity. A net long call has unbounded profit; a net short call has
  // unbounded loss.
  const netCallQuantity = active
    .filter((leg) => leg.right === "call")
    .reduce((sum, leg) => sum + legSign(leg.side) * leg.quantity, 0);
  const maxProfit =
    netCallQuantity > 0 ? Number.POSITIVE_INFINITY : Math.max(0, ...points.map((point) => point.value));
  const minValue = Math.min(0, ...points.map((point) => point.value));
  const maxLoss =
    netCallQuantity < 0 ? Number.POSITIVE_INFINITY : Math.abs(minValue);

  const breakevens: number[] = [];
  const addBreakeven = (value: number) => {
    if (!Number.isFinite(value) || value < 0) return;
    if (breakevens.some((existing) => Math.abs(existing - value) < 1e-7)) return;
    breakevens.push(value);
  };
  for (let index = 0; index < points.length; index += 1) {
    const point = points[index];
    if (Math.abs(point.value) < 1e-7) addBreakeven(point.spot);
    if (index === 0) continue;
    const previous = points[index - 1];
    const left = previous.value;
    const right = point.value;
    if (Math.abs(left) < 1e-7 || Math.abs(right) < 1e-7) continue;
    if ((left < 0 && right > 0) || (left > 0 && right < 0)) {
      const weight = Math.abs(left) / (Math.abs(left) + Math.abs(right));
      addBreakeven(previous.spot + weight * (point.spot - previous.spot));
    }
  }
  breakevens.sort((left, right) => left - right);
  return { netPremium, maxProfit, maxLoss, breakevens };
}

function expiryFor(rows: readonly OptionChainRow[], expiry: number | "all"): number | null {
  const expiries = [...new Set(rows.map((row) => row.expiryTs))]
    .filter((value) => Number.isFinite(value) && value > 0)
    .sort((left, right) => left - right);
  if (expiries.length === 0) return null;
  if (expiry !== "all" && expiries.includes(expiry)) return expiry;
  return expiries[0];
}

function nearestRow(
  rows: readonly OptionChainRow[],
  target: number,
): OptionChainRow | null {
  let best: OptionChainRow | null = null;
  let distance = Number.POSITIVE_INFINITY;
  for (const row of rows) {
    const strike = numberValue(row.strike);
    if (!Number.isFinite(strike)) continue;
    const next = Math.abs(strike - target);
    if (next < distance) {
      distance = next;
      best = row;
    }
  }
  return best;
}

function sortedByStrike(rows: readonly OptionChainRow[]): OptionChainRow[] {
  return [...rows].sort((left, right) => numberValue(left.strike) - numberValue(right.strike));
}

/**
 * Build the leg template for a preset on the active expiry.
 *
 * A missing wing returns an empty list rather than silently building a
 * different strategy; the UI shows "not enough strikes" for that chain.
 */
export function buildPresetLegs(
  preset: OptionStrategyPreset,
  rows: readonly OptionChainRow[],
  expiry: number | "all",
  underlying: number | null,
  quantity = 1,
): StrategyLeg[] {
  const expiryTs = expiryFor(rows, expiry);
  if (expiryTs === null) return [];
  const scoped = rows.filter((row) => row.expiryTs === expiryTs);
  const calls = sortedByStrike(scoped.filter((row) => row.option_side === "CALL"));
  const puts = sortedByStrike(scoped.filter((row) => row.option_side === "PUT"));
  if (calls.length === 0 && puts.length === 0) return [];
  const strikes = scoped
    .map((row) => numberValue(row.strike))
    .filter((value) => Number.isFinite(value) && value > 0);
  const target =
    underlying !== null && Number.isFinite(underlying) && underlying > 0
      ? underlying
      : strikes.sort((left, right) => left - right)[Math.floor(strikes.length / 2)] ?? 0;
  const atmCall = nearestRow(calls, target);
  const atmPut = nearestRow(puts, target);
  const atmStrike = atmCall
    ? numberValue(atmCall.strike)
    : atmPut
      ? numberValue(atmPut.strike)
      : target;
  const callAbove = calls.filter((row) => numberValue(row.strike) > atmStrike);
  const putBelow = puts
    .filter((row) => numberValue(row.strike) < atmStrike)
    .sort((left, right) => numberValue(right.strike) - numberValue(left.strike));
  const buy = (row: OptionChainRow | null | undefined): StrategyLeg | null =>
    row ? optionLegFromRow(row, "Buy", quantity) : null;
  const sell = (row: OptionChainRow | null | undefined): StrategyLeg | null =>
    row ? optionLegFromRow(row, "Sell", quantity) : null;

  switch (preset) {
    case "long_call":
      return atmCall ? [optionLegFromRow(atmCall, "Buy", quantity)] : [];
    case "long_put":
      return atmPut ? [optionLegFromRow(atmPut, "Buy", quantity)] : [];
    case "bull_call_spread": {
      const short = callAbove[0];
      const long = buy(atmCall);
      const shortLeg = sell(short);
      return long && shortLeg ? [long, shortLeg] : [];
    }
    case "bear_put_spread": {
      const short = putBelow[0];
      const long = buy(atmPut);
      const shortLeg = sell(short);
      return long && shortLeg ? [long, shortLeg] : [];
    }
    case "long_straddle": {
      const call = buy(atmCall);
      const put = buy(atmPut);
      return call && put ? [call, put] : [];
    }
    case "long_strangle": {
      const call = buy(callAbove[0]);
      const put = buy(putBelow[0]);
      return call && put ? [call, put] : [];
    }
    case "iron_condor": {
      const putSell = sell(putBelow[0]);
      const putBuy = buy(putBelow[1]);
      const callSell = sell(callAbove[0]);
      const callBuy = buy(callAbove[1]);
      return putSell && putBuy && callSell && callBuy
        ? [putSell, putBuy, callSell, callBuy]
        : [];
    }
    default:
      return [];
  }
}

export type IvRight = "call" | "put" | "both";

export interface IvPoint {
  expiryTs: number;
  right: "call" | "put";
  strike: number;
  iv: number;
  contract: number;
  symbol: string;
}

export interface IvSeries {
  expiryTs: number;
  right: "call" | "put";
  points: IvPoint[];
}

export interface IvSurfaceModel {
  expiries: number[];
  strikes: number[];
  series: IvSeries[];
  minIv: number;
  maxIv: number;
}

/** Group positive mark IVs by expiry/right, sorted by strike for charting. */
export function buildIvSurface(
  rows: readonly OptionChainRow[],
  expiry: number | "all",
  right: IvRight = "both",
): IvSurfaceModel {
  const points = new Map<string, IvPoint>();
  for (const row of rows) {
    if (expiry !== "all" && row.expiryTs !== expiry) continue;
    if (right !== "both" && row.option_side !== (right === "call" ? "CALL" : "PUT")) continue;
    const iv = numberValue(row.iv);
    const strike = numberValue(row.strike);
    // Deep ITM/OTM rows can carry a numerical sentinel IV (1e-6) when the
    // solver has no meaningful quote; it would flatten the whole surface.
    if (!(iv > 0.0001) || !(strike > 0) || !Number.isFinite(row.expiryTs)) continue;
    const point: IvPoint = {
      expiryTs: row.expiryTs,
      right: row.option_side === "CALL" ? "call" : "put",
      strike,
      iv,
      contract: row.contract,
      symbol: row.symbol,
    };
    points.set(`${point.expiryTs}:${point.right}:${point.strike}`, point);
  }
  const values = [...points.values()];
  const expiries = [...new Set(values.map((point) => point.expiryTs))].sort(
    (left, rightValue) => left - rightValue,
  );
  const strikes = [...new Set(values.map((point) => point.strike))].sort(
    (left, rightValue) => left - rightValue,
  );
  const seriesMap = new Map<string, IvSeries>();
  for (const point of values) {
    const key = `${point.expiryTs}:${point.right}`;
    const series = seriesMap.get(key) ?? {
      expiryTs: point.expiryTs,
      right: point.right,
      points: [],
    };
    series.points.push(point);
    seriesMap.set(key, series);
  }
  const series = [...seriesMap.values()]
    .map((entry) => ({
      ...entry,
      points: entry.points.sort((left, rightValue) => left.strike - rightValue.strike),
    }))
    .sort(
      (left, rightValue) =>
        left.expiryTs - rightValue.expiryTs || left.right.localeCompare(rightValue.right),
    );
  const ivs = values.map((point) => point.iv);
  return {
    expiries,
    strikes,
    series,
    minIv: ivs.length > 0 ? Math.min(...ivs) : 0,
    maxIv: ivs.length > 0 ? Math.max(...ivs) : 0,
  };
}
