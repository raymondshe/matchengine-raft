// Pure technical-indicator calculations for the terminal chart.
//
// Bars arrive in ascending time order. Every series is returned with the
// source bar's timestamp so the chart can align overlays with candles; periods
// are fixed presets rather than arbitrary user input, which keeps the UI and
// the calculation deterministic.

export const CHART_INDICATOR_KEYS = ["ma", "ema", "boll", "vwap"] as const;
export type ChartIndicatorKey = (typeof CHART_INDICATOR_KEYS)[number];

export const CHART_INDICATOR_META: Record<
  ChartIndicatorKey,
  { label: string; title: string }
> = {
  ma: { label: "MA", title: "Simple moving averages · MA(7) / MA(25)" },
  ema: { label: "EMA", title: "Exponential moving averages · EMA(12) / EMA(26)" },
  boll: { label: "BOLL", title: "Bollinger Bands · 20-period, 2σ" },
  vwap: { label: "VWAP", title: "Volume-weighted average price over the loaded bars" },
};

export interface IndicatorBar {
  time: number;
  high: number;
  low: number;
  close: number;
  volume: number;
}

export interface IndicatorPoint {
  time: number;
  value: number;
}

export interface BollingerSeries {
  middle: IndicatorPoint[];
  upper: IndicatorPoint[];
  lower: IndicatorPoint[];
}

export interface MovingAveragePair {
  short: IndicatorPoint[];
  long: IndicatorPoint[];
}

export const MA_PERIODS = { short: 7, long: 25 } as const;
export const EMA_PERIODS = { short: 12, long: 26 } as const;
export const BOLL_PERIOD = 20;
export const BOLL_MULTIPLIER = 2;

function validPrice(value: number): boolean {
  return Number.isFinite(value) && value > 0;
}

/** Simple moving average over closes; emits only complete windows. */
export function sma(bars: readonly IndicatorBar[], period: number): IndicatorPoint[] {
  if (!Number.isInteger(period) || period <= 0 || bars.length < period) return [];
  const out: IndicatorPoint[] = [];
  let sum = 0;
  for (let index = 0; index < bars.length; index += 1) {
    const price = bars[index].close;
    if (!validPrice(price)) return out;
    sum += price;
    if (index >= period) {
      sum -= bars[index - period].close;
    }
    if (index >= period - 1) {
      out.push({ time: bars[index].time, value: sum / period });
    }
  }
  return out;
}

/** Exponential moving average seeded with the first period's SMA. */
export function ema(bars: readonly IndicatorBar[], period: number): IndicatorPoint[] {
  if (!Number.isInteger(period) || period <= 0 || bars.length < period) return [];
  for (let index = 0; index < period; index += 1) {
    if (!validPrice(bars[index].close)) return [];
  }
  const out: IndicatorPoint[] = [];
  let seed = 0;
  for (let index = 0; index < period; index += 1) seed += bars[index].close;
  let value = seed / period;
  out.push({ time: bars[period - 1].time, value });
  const multiplier = 2 / (period + 1);
  for (let index = period; index < bars.length; index += 1) {
    const price = bars[index].close;
    if (!validPrice(price)) break;
    value = price * multiplier + value * (1 - multiplier);
    out.push({ time: bars[index].time, value });
  }
  return out;
}

/** Bollinger Bands: SMA middle band and population-standard-deviation bands. */
export function bollinger(
  bars: readonly IndicatorBar[],
  period = BOLL_PERIOD,
  multiplier = BOLL_MULTIPLIER,
): BollingerSeries {
  const middle = sma(bars, period);
  if (middle.length === 0) return { middle: [], upper: [], lower: [] };
  const upper: IndicatorPoint[] = [];
  const lower: IndicatorPoint[] = [];
  for (let index = period - 1; index < bars.length; index += 1) {
    const mean = middle[index - (period - 1)]?.value;
    if (!Number.isFinite(mean)) break;
    let variance = 0;
    for (let offset = index - period + 1; offset <= index; offset += 1) {
      const difference = bars[offset].close - (mean as number);
      variance += difference * difference;
    }
    const deviation = Math.sqrt(variance / period);
    upper.push({ time: bars[index].time, value: (mean as number) + multiplier * deviation });
    lower.push({ time: bars[index].time, value: (mean as number) - multiplier * deviation });
  }
  return { middle, upper, lower };
}

/**
 * Cumulative VWAP over the provided bars using typical price (H+L+C)/3 and
 * traded volume. Bars without volume keep the running VWAP; if no volume has
 * been seen yet no point is emitted.
 */
export function vwap(bars: readonly IndicatorBar[]): IndicatorPoint[] {
  const out: IndicatorPoint[] = [];
  let cumulativePV = 0;
  let cumulativeVolume = 0;
  for (const bar of bars) {
    const volume = Number.isFinite(bar.volume) && bar.volume > 0 ? bar.volume : 0;
    const typical = (bar.high + bar.low + bar.close) / 3;
    if (volume > 0 && Number.isFinite(typical) && typical > 0) {
      cumulativePV += typical * volume;
      cumulativeVolume += volume;
    }
    if (cumulativeVolume > 0) {
      out.push({ time: bar.time, value: cumulativePV / cumulativeVolume });
    }
  }
  return out;
}

export function movingAveragePair(
  bars: readonly IndicatorBar[],
  periods: { short: number; long: number } = MA_PERIODS,
): MovingAveragePair {
  return {
    short: sma(bars, periods.short),
    long: sma(bars, periods.long),
  };
}

export function emaPair(
  bars: readonly IndicatorBar[],
  periods: { short: number; long: number } = EMA_PERIODS,
): MovingAveragePair {
  return {
    short: ema(bars, periods.short),
    long: ema(bars, periods.long),
  };
}

export function parseChartIndicators(raw: string | null | undefined): ChartIndicatorKey[] {
  if (!raw) return [];
  const wanted = new Set(
    raw
      .split(",")
      .map((entry) => entry.trim().toLowerCase())
      .filter((entry): entry is ChartIndicatorKey =>
        (CHART_INDICATOR_KEYS as readonly string[]).includes(entry),
      ),
  );
  return CHART_INDICATOR_KEYS.filter((key) => wanted.has(key));
}

export function toggleChartIndicator(
  current: readonly ChartIndicatorKey[],
  key: ChartIndicatorKey,
): ChartIndicatorKey[] {
  const next = new Set(current);
  if (next.has(key)) next.delete(key);
  else next.add(key);
  return CHART_INDICATOR_KEYS.filter((entry) => next.has(entry));
}
