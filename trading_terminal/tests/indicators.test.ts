// Indicator calculation tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  CHART_INDICATOR_KEYS,
  BOLL_MULTIPLIER,
  BOLL_PERIOD,
  EMA_PERIODS,
  MA_PERIODS,
  bollinger,
  ema,
  emaPair,
  movingAveragePair,
  parseChartIndicators,
  sma,
  toggleChartIndicator,
  vwap,
  type IndicatorBar,
} from "../src/lib/indicators";

function bars(closes: number[], volumes?: number[]): IndicatorBar[] {
  return closes.map((close, index) => ({
    time: 1_000 + index * 60,
    high: close + 1,
    low: close - 1,
    close,
    volume: volumes?.[index] ?? 10,
  }));
}

test("SMA emits complete windows aligned to bar timestamps", () => {
  const series = sma(bars([1, 2, 3, 4, 5]), 3);
  assert.deepEqual(
    series,
    [
      { time: 1_120, value: 2 },
      { time: 1_180, value: 3 },
      { time: 1_240, value: 4 },
    ],
  );
  assert.deepEqual(sma(bars([1, 2]), 3), []);
  assert.deepEqual(sma(bars([1, 2, 3]), 0), []);
});

test("EMA seeds from the first SMA and applies the smoothing factor", () => {
  const series = ema(bars([1, 2, 3, 4, 5]), 3);
  // seed = 2, multiplier = 0.5: next = 4*.5 + 2*.5 = 3, next = 5*.5 + 3*.5 = 4
  assert.deepEqual(series, [
    { time: 1_120, value: 2 },
    { time: 1_180, value: 3 },
    { time: 1_240, value: 4 },
  ]);
  assert.deepEqual(ema(bars([1, 2]), 3), []);
});

test("Bollinger Bands use a 20-period SMA and population standard deviation", () => {
  const closes = Array.from({ length: 25 }, (_, index) => 100 + index);
  const bands = bollinger(bars(closes));
  assert.equal(bands.middle.length, 25 - BOLL_PERIOD + 1);
  assert.equal(bands.upper.length, bands.middle.length);
  assert.equal(bands.lower.length, bands.middle.length);
  const first = bands.middle[0];
  const lastIndex = 24;
  const window = closes.slice(lastIndex - BOLL_PERIOD + 1, lastIndex + 1);
  const mean = window.reduce((sum, value) => sum + value, 0) / BOLL_PERIOD;
  const variance = window.reduce((sum, value) => sum + (value - mean) ** 2, 0) / BOLL_PERIOD;
  const deviation = Math.sqrt(variance);
  assert.equal(bands.middle[bands.middle.length - 1].value, mean);
  assert.equal(bands.upper[bands.upper.length - 1].value, mean + BOLL_MULTIPLIER * deviation);
  assert.equal(bands.lower[bands.lower.length - 1].value, mean - BOLL_MULTIPLIER * deviation);
  assert.equal(first.time, 1_000 + (BOLL_PERIOD - 1) * 60);
  assert.ok(bands.upper.at(-1)!.value > bands.middle.at(-1)!.value);
  assert.ok(bands.middle.at(-1)!.value > bands.lower.at(-1)!.value);
});

test("VWAP weights typical price by volume and keeps the last value on zero-volume bars", () => {
  const series = vwap([
    { time: 1, high: 10, low: 8, close: 9, volume: 10 }, // typical 9 * 10
    { time: 2, high: 14, low: 12, close: 13, volume: 30 }, // typical 13 * 30
    { time: 3, high: 20, low: 18, close: 19, volume: 0 },
  ]);
  assert.equal(series.length, 3);
  assert.equal(series[0].value, 9);
  assert.equal(series[1].value, (9 * 10 + 13 * 30) / 40);
  assert.equal(series[2].value, (9 * 10 + 13 * 30) / 40);
  assert.deepEqual(vwap([{ time: 1, high: 10, low: 8, close: 9, volume: 0 }]), []);
});

test("moving-average pair helpers use the preset periods", () => {
  const input = bars(Array.from({ length: 30 }, (_, index) => index + 1));
  const ma = movingAveragePair(input, MA_PERIODS);
  assert.equal(ma.short.length, 30 - MA_PERIODS.short + 1);
  assert.equal(ma.long.length, 30 - MA_PERIODS.long + 1);
  const emaValues = emaPair(input, EMA_PERIODS);
  assert.equal(emaValues.short.length, 30 - EMA_PERIODS.short + 1);
  assert.equal(emaValues.long.length, 30 - EMA_PERIODS.long + 1);
});

test("indicator preference parsing is canonical and ignores malformed entries", () => {
  assert.deepEqual(parseChartIndicators("vwap, MA, bogus,ema,ma"), ["ma", "ema", "vwap"]);
  assert.deepEqual(parseChartIndicators(""), []);
  assert.deepEqual(parseChartIndicators(null), []);
  assert.deepEqual(parseChartIndicators("boll"), ["boll"]);
  assert.deepEqual(toggleChartIndicator(["ma"], "boll"), ["ma", "boll"]);
  assert.deepEqual(toggleChartIndicator(["ma", "boll"], "ma"), ["boll"]);
  assert.deepEqual(toggleChartIndicator(CHART_INDICATOR_KEYS, "ema"), ["ma", "boll", "vwap"]);
});

test("indicator metadata covers every supported key", () => {
  assert.deepEqual([...CHART_INDICATOR_KEYS], ["ma", "ema", "boll", "vwap"]);
  assert.equal(MA_PERIODS.short, 7);
  assert.equal(MA_PERIODS.long, 25);
  assert.equal(EMA_PERIODS.short, 12);
  assert.equal(EMA_PERIODS.long, 26);
  assert.equal(BOLL_PERIOD, 20);
  assert.equal(BOLL_MULTIPLIER, 2);
});
