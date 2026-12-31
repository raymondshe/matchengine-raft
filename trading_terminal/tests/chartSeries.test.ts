// Chart dirty-version and incremental indicator tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import type { Bar } from "../src/lib/bars";
import {
  barChangeKind,
  fullIndicatorState,
  updateIndicatorState,
  type IndicatorState,
} from "../src/lib/chartSeries";
import { CHART_INDICATOR_KEYS, type IndicatorPoint } from "../src/lib/indicators";

function makeBar(time: number, close: number, volume = 10): Bar {
  return {
    time,
    open: close - 0.5,
    high: close + 1,
    low: close - 1,
    close,
    volume,
    closed: false,
  };
}

function makeBars(count: number, volumes?: (index: number) => number): Bar[] {
  return Array.from({ length: count }, (_, index) =>
    makeBar(1_000 + index * 60, 100 + Math.sin(index / 3) * 5 + index * 0.2, volumes?.(index) ?? 10),
  );
}

function closePoints(left: IndicatorPoint[], right: IndicatorPoint[]): void {
  assert.equal(left.length, right.length);
  for (let index = 0; index < left.length; index += 1) {
    assert.equal(left[index].time, right[index].time);
    assert.ok(
      Math.abs(left[index].value - right[index].value) < 1e-9,
      `point ${index}: ${left[index].value} != ${right[index].value}`,
    );
  }
}

function closeState(actual: IndicatorState, expected: IndicatorState): void {
  assert.deepEqual(Object.keys(actual).sort(), Object.keys(expected).sort());
  if (expected.ma) {
    closePoints(actual.ma!.short, expected.ma.short);
    closePoints(actual.ma!.long, expected.ma.long);
  }
  if (expected.ema) {
    closePoints(actual.ema!.short, expected.ema.short);
    closePoints(actual.ema!.long, expected.ema.long);
  }
  if (expected.boll) {
    closePoints(actual.boll!.middle, expected.boll.middle);
    closePoints(actual.boll!.upper, expected.boll.upper);
    closePoints(actual.boll!.lower, expected.boll.lower);
  }
  if (expected.vwap) closePoints(actual.vwap!, expected.vwap);
}

test("barChangeKind separates idle, tail, append and replacement changes", () => {
  const bars = makeBars(5);
  assert.equal(barChangeKind(bars, bars), "none");
  assert.equal(barChangeKind(bars, bars.map((entry) => ({ ...entry }))), "none");
  const tail = bars.map((entry, index) => (index === 4 ? { ...entry, close: 999 } : entry));
  assert.equal(barChangeKind(bars, tail), "tail");
  const middle = bars.map((entry, index) => (index === 2 ? { ...entry, close: 999 } : entry));
  assert.equal(barChangeKind(bars, middle), "replace");
  assert.equal(barChangeKind(bars, [...bars, makeBar(2_000, 123)]), "append");
  assert.equal(barChangeKind(bars, [makeBar(1_000, 99), ...bars]), "replace");
  assert.equal(barChangeKind([], []), "none");
  assert.equal(barChangeKind([], [makeBar(60, 1)]), "replace");
  assert.equal(barChangeKind(bars, []), "replace");
  assert.equal(barChangeKind(bars, bars.slice(1)), "replace");
});

test("fullIndicatorState computes only enabled overlays", () => {
  const bars = makeBars(40);
  assert.deepEqual(fullIndicatorState(bars, []), {});
  const onlyMa = fullIndicatorState(bars, ["ma"]);
  assert.deepEqual(Object.keys(onlyMa), ["ma"]);
  const all = fullIndicatorState(bars, CHART_INDICATOR_KEYS);
  assert.deepEqual(Object.keys(all).sort(), ["boll", "ema", "ma", "vwap"]);
  assert.equal(all.ma!.long.length, 16);
  assert.equal(all.vwap!.length, 40);
});

test("incremental state matches a full rebuild for appends across period thresholds", () => {
  const bars = makeBars(45);
  let previousBars: Bar[] = [bars[0]];
  let state = updateIndicatorState({}, previousBars, "replace", CHART_INDICATOR_KEYS);
  closeState(state, fullIndicatorState(previousBars, CHART_INDICATOR_KEYS));
  for (let index = 1; index < bars.length; index += 1) {
    const nextBars = bars.slice(0, index + 1);
    const change = barChangeKind(previousBars, nextBars);
    assert.equal(change, "append");
    state = updateIndicatorState(state, nextBars, change, CHART_INDICATOR_KEYS);
    closeState(state, fullIndicatorState(nextBars, CHART_INDICATOR_KEYS));
    previousBars = nextBars;
  }
});

test("incremental tail updates match a full rebuild around each period seed", () => {
  for (const count of [7, 8, 12, 13, 20, 21, 25, 26, 27, 40]) {
    const bars = makeBars(count);
    const base = fullIndicatorState(bars, CHART_INDICATOR_KEYS);
    const changed = bars.map((entry, index) =>
      index === bars.length - 1
        ? { ...entry, high: entry.high + 2, low: entry.low - 1, close: entry.close + 1.5, volume: entry.volume + 4 }
        : entry,
    );
    assert.equal(barChangeKind(bars, changed), "tail");
    const state = updateIndicatorState(base, changed, "tail", CHART_INDICATOR_KEYS);
    closeState(state, fullIndicatorState(changed, CHART_INDICATOR_KEYS));
  }
});

test("incremental updates respect the active indicator subset", () => {
  const bars = makeBars(30);
  const active = ["ma", "vwap"] as const;
  let state = fullIndicatorState(bars, active);
  const appended = [...bars, makeBar(2_800, 321)];
  state = updateIndicatorState(state, appended, "append", active);
  closeState(state, fullIndicatorState(appended, active));
  assert.deepEqual(Object.keys(state).sort(), ["ma", "vwap"]);
  const toggled = updateIndicatorState(state, appended, "append", ["boll"]);
  closeState(toggled, fullIndicatorState(appended, ["boll"]));
  assert.deepEqual(Object.keys(toggled), ["boll"]);
});

test("replace changes rebuild everything and ignore stale cached state", () => {
  const bars = makeBars(30);
  const stale = fullIndicatorState(makeBars(10), CHART_INDICATOR_KEYS);
  const state = updateIndicatorState(stale, bars, "replace", CHART_INDICATOR_KEYS);
  closeState(state, fullIndicatorState(bars, CHART_INDICATOR_KEYS));
});

test("VWAP tail and append handle volume first appearing on the newest bar", () => {
  const zeroThrough = (last: number) => (index: number) => (index === last ? 5 : 0);
  const bars = makeBars(8, zeroThrough(7));
  const priorBars = bars.slice(0, 7);
  const prior = fullIndicatorState(priorBars, ["vwap"]);
  assert.deepEqual(prior.vwap, []);

  const appended = updateIndicatorState(prior, bars, "append", ["vwap"]);
  closeState(appended, fullIndicatorState(bars, ["vwap"]));

  const tailed = bars.map((entry, index) =>
    index === 7 ? { ...entry, close: entry.close + 3, high: entry.high + 3, volume: 9 } : entry,
  );
  const tailState = updateIndicatorState(appended, tailed, "tail", ["vwap"]);
  closeState(tailState, fullIndicatorState(tailed, ["vwap"]));

  const emptied = bars.map((entry, index) => (index === 7 ? { ...entry, volume: 0 } : entry));
  const emptyState = updateIndicatorState(prior, emptied, "append", ["vwap"]);
  closeState(emptyState, fullIndicatorState(emptied, ["vwap"]));
});

test("invalid prices fall back to the exact full indicator calculation", () => {
  const bars = makeBars(30);
  const base = fullIndicatorState(bars, CHART_INDICATOR_KEYS);
  const broken = bars.map((entry, index) =>
    index === 29 ? { ...entry, high: 0, low: 0, close: 0 } : entry,
  );
  const state = updateIndicatorState(base, broken, "tail", CHART_INDICATOR_KEYS);
  closeState(state, fullIndicatorState(broken, CHART_INDICATOR_KEYS));
});

test("short prefixes with no complete indicator window stay empty", () => {
  const bars = makeBars(2);
  const state = updateIndicatorState({}, bars, "append", CHART_INDICATOR_KEYS);
  closeState(state, fullIndicatorState(bars, CHART_INDICATOR_KEYS));
  assert.deepEqual(state.ma, { short: [], long: [] });
  assert.deepEqual(state.ema, { short: [], long: [] });
  assert.deepEqual(state.boll, { middle: [], upper: [], lower: [] });
});
