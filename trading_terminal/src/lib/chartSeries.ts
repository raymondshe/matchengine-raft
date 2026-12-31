// Pure incremental bookkeeping for the candlestick chart.
//
// The feed publishes immutable bar snapshots; a quiet market republishes the
// same array. `barChangeKind` classifies a publication so the chart can skip
// painting entirely, update just the right edge, or fall back to a full
// `setData` after a symbol/interval/history replacement.
//
// Indicator state follows the same idea: on a tail change only the newest
// point of each enabled overlay is recomputed. Every incremental path checks
// its expected shape and returns `null` for the caller to fall back to the
// full pure calculation, so edge cases (invalid prices, first complete window,
// volume first appearing on the last bar) stay identical to a full rebuild.

import { barsEqual, type Bar } from "./bars";
import {
  BOLL_MULTIPLIER,
  BOLL_PERIOD,
  EMA_PERIODS,
  MA_PERIODS,
  bollinger,
  ema,
  emaPair,
  movingAveragePair,
  sma,
  vwap,
  type BollingerSeries,
  type ChartIndicatorKey,
  type IndicatorPoint,
  type MovingAveragePair,
} from "./indicators";

export type BarChange = "none" | "tail" | "append" | "replace";

/** Classifies how `next` differs from `previous`. */
export function barChangeKind(
  previous: readonly Bar[],
  next: readonly Bar[],
): BarChange {
  if (previous === next) return "none";
  if (previous.length === 0) return next.length === 0 ? "none" : "replace";
  if (next.length === 0) return "replace";
  if (next.length === previous.length) {
    for (let index = 0; index < previous.length - 1; index += 1) {
      if (!barsEqual(previous[index], next[index])) return "replace";
    }
    return barsEqual(previous[previous.length - 1], next[next.length - 1])
      ? "none"
      : "tail";
  }
  if (next.length === previous.length + 1) {
    for (let index = 0; index < previous.length; index += 1) {
      if (!barsEqual(previous[index], next[index])) return "replace";
    }
    return "append";
  }
  return "replace";
}

export interface IndicatorState {
  ma?: MovingAveragePair;
  ema?: MovingAveragePair;
  boll?: BollingerSeries;
  vwap?: IndicatorPoint[];
}

/** Full pure rebuild of only the enabled overlays. */
export function fullIndicatorState(
  bars: readonly Bar[],
  active: readonly ChartIndicatorKey[],
): IndicatorState {
  const wanted = new Set(active);
  const state: IndicatorState = {};
  if (wanted.has("ma")) state.ma = movingAveragePair(bars, MA_PERIODS);
  if (wanted.has("ema")) state.ema = emaPair(bars, EMA_PERIODS);
  if (wanted.has("boll")) state.boll = bollinger(bars, BOLL_PERIOD, BOLL_MULTIPLIER);
  if (wanted.has("vwap")) state.vwap = vwap(bars);
  return state;
}

function validPrice(value: number): boolean {
  return Number.isFinite(value) && value > 0;
}

function smaTailPoint(
  bars: readonly Bar[],
  period: number,
  index: number,
): IndicatorPoint | null {
  if (index < period - 1) return null;
  let sum = 0;
  for (let offset = index - period + 1; offset <= index; offset += 1) {
    const close = bars[offset].close;
    if (!validPrice(close)) return null;
    sum += close;
  }
  return { time: bars[index].time, value: sum / period };
}

function smaTail(
  previous: readonly IndicatorPoint[],
  nextBars: readonly Bar[],
  period: number,
  change: "tail" | "append",
): IndicatorPoint[] | null {
  const count = nextBars.length;
  const expectedPrevious = Math.max(
    0,
    (change === "append" ? count - 1 : count) - period + 1,
  );
  if (previous.length !== expectedPrevious) return null;
  const point = smaTailPoint(nextBars, period, count - 1);
  if (!point) {
    return count < period ? previous.slice() : null;
  }
  if (change === "append") return [...previous, point];
  if (expectedPrevious === 0) return [point];
  return [...previous.slice(0, -1), point];
}

function emaNextValue(previous: number, close: number, period: number): number {
  const multiplier = 2 / (period + 1);
  return close * multiplier + previous * (1 - multiplier);
}

function emaSeed(bars: readonly Bar[], period: number, index: number): number | null {
  const point = smaTailPoint(bars, period, index);
  return point ? point.value : null;
}

function emaTail(
  previous: readonly IndicatorPoint[],
  nextBars: readonly Bar[],
  period: number,
  change: "tail" | "append",
): IndicatorPoint[] | null {
  const count = nextBars.length;
  if (count < period) {
    return previous.length === 0 ? previous.slice() : null;
  }
  const lastBar = nextBars[count - 1];
  if (!validPrice(lastBar.close)) return null;
  if (change === "append") {
    const expectedPrevious = Math.max(0, count - 1 - period + 1);
    if (previous.length !== expectedPrevious) return null;
    if (expectedPrevious === 0) {
      const seed = emaSeed(nextBars, period, count - 1);
      return seed === null ? null : [{ time: lastBar.time, value: seed }];
    }
    const prior = previous[expectedPrevious - 1];
    if (!prior || prior.time !== nextBars[count - 2].time) return null;
    return [
      ...previous,
      { time: lastBar.time, value: emaNextValue(prior.value, lastBar.close, period) },
    ];
  }
  const expectedPrevious = count - period + 1;
  if (previous.length !== expectedPrevious) return null;
  if (expectedPrevious === 1) {
    const seed = emaSeed(nextBars, period, count - 1);
    return seed === null ? null : [{ time: lastBar.time, value: seed }];
  }
  const prior = previous[expectedPrevious - 2];
  if (!prior || prior.time !== nextBars[count - 2].time) return null;
  return [
    ...previous.slice(0, -1),
    { time: lastBar.time, value: emaNextValue(prior.value, lastBar.close, period) },
  ];
}

interface BollPoint {
  middle: IndicatorPoint;
  upper: IndicatorPoint;
  lower: IndicatorPoint;
}

function bollTailPoint(
  bars: readonly Bar[],
  index: number,
  period: number,
  multiplier: number,
): BollPoint | null {
  if (index < period - 1) return null;
  let sum = 0;
  for (let offset = index - period + 1; offset <= index; offset += 1) {
    const close = bars[offset].close;
    if (!validPrice(close)) return null;
    sum += close;
  }
  const mean = sum / period;
  let variance = 0;
  for (let offset = index - period + 1; offset <= index; offset += 1) {
    const difference = bars[offset].close - mean;
    variance += difference * difference;
  }
  const deviation = Math.sqrt(variance / period);
  const time = bars[index].time;
  return {
    middle: { time, value: mean },
    upper: { time, value: mean + multiplier * deviation },
    lower: { time, value: mean - multiplier * deviation },
  };
}

function bollTail(
  previous: BollingerSeries,
  nextBars: readonly Bar[],
  period: number,
  multiplier: number,
  change: "tail" | "append",
): BollingerSeries | null {
  const count = nextBars.length;
  const expectedPrevious = Math.max(
    0,
    (change === "append" ? count - 1 : count) - period + 1,
  );
  if (
    previous.middle.length !== expectedPrevious ||
    previous.upper.length !== expectedPrevious ||
    previous.lower.length !== expectedPrevious
  ) {
    return null;
  }
  const point = bollTailPoint(nextBars, count - 1, period, multiplier);
  if (!point) {
    return count < period
      ? { middle: previous.middle.slice(), upper: previous.upper.slice(), lower: previous.lower.slice() }
      : null;
  }
  const merge = (series: IndicatorPoint[], nextPoint: IndicatorPoint) =>
    change === "append" ? [...series, nextPoint] : [...series.slice(0, -1), nextPoint];
  return {
    middle: merge(previous.middle, point.middle),
    upper: merge(previous.upper, point.upper),
    lower: merge(previous.lower, point.lower),
  };
}

function vwapTail(
  previous: readonly IndicatorPoint[],
  nextBars: readonly Bar[],
  change: "tail" | "append",
): IndicatorPoint[] | null {
  const count = nextBars.length;
  if (count === 0) return previous.length === 0 ? previous.slice() : null;
  let cumulativePV = 0;
  let cumulativeVolume = 0;
  let emittedBeforeLast = 0;
  for (let index = 0; index < count - 1; index += 1) {
    const bar = nextBars[index];
    const volume = Number.isFinite(bar.volume) && bar.volume > 0 ? bar.volume : 0;
    const typical = (bar.high + bar.low + bar.close) / 3;
    if (volume > 0 && Number.isFinite(typical) && typical > 0) {
      cumulativePV += typical * volume;
      cumulativeVolume += volume;
    }
    if (cumulativeVolume > 0) emittedBeforeLast += 1;
  }
  const last = nextBars[count - 1];
  const lastVolume = Number.isFinite(last.volume) && last.volume > 0 ? last.volume : 0;
  const lastTypical = (last.high + last.low + last.close) / 3;
  if (lastVolume > 0 && Number.isFinite(lastTypical) && lastTypical > 0) {
    cumulativePV += lastTypical * lastVolume;
    cumulativeVolume += lastVolume;
  }
  const lastPoint: IndicatorPoint | null =
    cumulativeVolume > 0 ? { time: last.time, value: cumulativePV / cumulativeVolume } : null;

  if (change === "append") {
    if (previous.length !== emittedBeforeLast) return null;
    if (!lastPoint) return previous.slice();
    return [...previous, lastPoint];
  }

  if (emittedBeforeLast > 0) {
    // Volume existed before the last bar, so both the old and new last bar
    // emitted a point.
    if (!lastPoint || previous.length !== emittedBeforeLast + 1) return null;
    return [...previous.slice(0, -1), lastPoint];
  }
  if (!lastPoint) {
    return previous.length === 0 ? previous.slice() : null;
  }
  if (previous.length === 0 || previous.length === 1) return [lastPoint];
  return null;
}

/**
 * Advances cached indicator overlays for an unchanged-prefix bar change.
 * `active` is expected to match the keys present in `previous`; toggles use
 * `fullIndicatorState` instead.
 */
export function updateIndicatorState(
  previous: IndicatorState,
  nextBars: readonly Bar[],
  change: Exclude<BarChange, "none">,
  active: readonly ChartIndicatorKey[],
): IndicatorState {
  if (change === "replace") return fullIndicatorState(nextBars, active);
  const wanted = new Set(active);
  const state: IndicatorState = {};
  if (wanted.has("ma")) {
    state.ma = {
      short:
        (previous.ma && smaTail(previous.ma.short, nextBars, MA_PERIODS.short, change)) ||
        sma(nextBars, MA_PERIODS.short),
      long:
        (previous.ma && smaTail(previous.ma.long, nextBars, MA_PERIODS.long, change)) ||
        sma(nextBars, MA_PERIODS.long),
    };
  }
  if (wanted.has("ema")) {
    state.ema = {
      short:
        (previous.ema && emaTail(previous.ema.short, nextBars, EMA_PERIODS.short, change)) ||
        ema(nextBars, EMA_PERIODS.short),
      long:
        (previous.ema && emaTail(previous.ema.long, nextBars, EMA_PERIODS.long, change)) ||
        ema(nextBars, EMA_PERIODS.long),
    };
  }
  if (wanted.has("boll")) {
    state.boll =
      (previous.boll &&
        bollTail(previous.boll, nextBars, BOLL_PERIOD, BOLL_MULTIPLIER, change)) ||
      bollinger(nextBars, BOLL_PERIOD, BOLL_MULTIPLIER);
  }
  if (wanted.has("vwap")) {
    state.vwap =
      (previous.vwap && vwapTail(previous.vwap, nextBars, change)) || vwap(nextBars);
  }
  return state;
}
