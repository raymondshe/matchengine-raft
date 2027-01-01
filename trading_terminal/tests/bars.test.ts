// Bar store snapshot caching and dirty-version publication tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  BarStore,
  CHART_INTERVALS,
  barsEqual,
  chartIntervalLabel,
  publishBars,
  type Bar,
  type BarSubscriber,
} from "../src/lib/bars";

function bar(time: number, close: number, volume = 1, closed = false): Bar {
  return { time, open: close, high: close, low: close, close, volume, closed };
}

test("chart interval tabs cover every supported bar interval in display order", () => {
  assert.deepEqual([...CHART_INTERVALS], ["1s", "1m", "5m", "15m", "30m", "1h", "4h", "1d"]);
  assert.deepEqual(
    CHART_INTERVALS.map(chartIntervalLabel),
    ["1s", "1m", "5m", "15m", "30m", "1H", "4H", "1D"],
  );
});

test("bar snapshots are cached until the interval's dirty version changes", () => {
  const store = new BarStore();
  const empty = store.series("1m");
  assert.deepEqual(empty, []);
  assert.equal(store.series("1m"), empty);
  assert.equal(store.version("1m"), 0);

  store.addTrade(61_000, 10, 2);
  const afterTrade = store.series("1m");
  assert.equal(afterTrade.length, 1);
  assert.equal(afterTrade[0].time, 60);
  assert.equal(afterTrade[0].volume, 2);
  assert.equal(store.series("1m"), afterTrade);
  assert.equal(store.version("1m"), 1);
  assert.equal(store.version("1s"), 1);
  assert.equal(store.series("1s")[0].time, 61);

  // Invalid prints never dirty a snapshot.
  store.addTrade(0, 10, 1);
  store.addTrade(62_000, 0, 1);
  store.addTrade(63_000, 10, Number.NaN);
  assert.equal(store.series("1m"), afterTrade);
  assert.equal(store.version("1m"), 1);
});

test("tail updates publish fresh objects so prior snapshots stay immutable", () => {
  const store = new BarStore();
  store.addTrade(61_000, 10, 2);
  const before = store.series("1m");
  store.addTrade(62_000, 12, 3);
  const after = store.series("1m");
  assert.notEqual(after, before);
  assert.equal(before[0].close, 10);
  assert.equal(before[0].volume, 2);
  assert.equal(after[0].close, 12);
  assert.equal(after[0].volume, 5);
  assert.equal(after[0].high, 12);
  assert.equal(after[0].low, 10);
});

test("closed bars reject later trades and identical server bars stay clean", () => {
  const store = new BarStore();
  store.applyServerBar("1m", { ...bar(60, 10, 2, true) });
  const sealed = store.series("1m");
  const version = store.version("1m");
  store.addTrade(62_000, 12, 3);
  assert.equal(store.series("1m"), sealed);
  assert.equal(store.version("1m"), version);

  store.applyServerBar("1m", { ...bar(60, 10, 2, true) });
  assert.equal(store.version("1m"), version);
  store.applyServerBar("1m", { ...bar(120, 11, 1, false) });
  assert.notEqual(store.series("1m"), sealed);
  assert.equal(store.version("1m"), version + 1);
  const open = store.series("1m")[1];
  store.applyServerBar("1m", { ...bar(120, 11, 1, true) });
  assert.equal(store.series("1m")[1].closed, true);
  assert.notEqual(store.series("1m")[1], open);
});

test("history bars merge without reopening closed windows or dirtying no-ops", () => {
  const store = new BarStore();
  store.applyHistoryBars("1m", [bar(60, 10, 2, true), bar(120, 11, 1, false)]);
  const first = store.series("1m");
  const version = store.version("1m");
  store.applyHistoryBars("1m", [bar(60, 10, 2, true), bar(120, 11, 1, false)]);
  assert.equal(store.series("1m"), first);
  assert.equal(store.version("1m"), version);

  store.applyHistoryBars("1m", [bar(60, 99, 9, false), bar(180, 12, 1, true)]);
  const merged = store.series("1m");
  assert.deepEqual(
    merged.map((entry) => [entry.time, entry.close, entry.volume, entry.closed]),
    [
      [60, 10, 2, true],
      [120, 11, 1, false],
      [180, 12, 1, true],
    ],
  );
  assert.equal(store.version("1m"), version + 1);
});

test("older windows cannot be resurrected after a newer closed bar", () => {
  const store = new BarStore();
  store.applyServerBar("1m", { ...bar(60, 10, 2, true) });
  store.addTrade(30_000, 9, 1);
  assert.deepEqual(
    store.series("1m").map((entry) => entry.time),
    [60],
  );
});

test("reset empties every interval and invalidates cached snapshots", () => {
  const store = new BarStore();
  store.addTrade(61_000, 10, 1);
  const before = store.series("1m");
  const version = store.version("1m");
  store.reset();
  const after = store.series("1m");
  assert.notEqual(after, before);
  assert.deepEqual(after, []);
  assert.equal(store.version("1m"), version + 1);
});

test("history window cap drops the oldest bars", () => {
  const store = new BarStore();
  const bars = Array.from({ length: 1_805 }, (_, index) =>
    bar((index + 1) * 60, 10 + index, 1, true),
  );
  store.applyHistoryBars("1m", bars);
  const series = store.series("1m");
  assert.equal(series.length, 1_800);
  assert.equal(series[0].time, 6 * 60);
  assert.equal(series[1_799].time, 1_805 * 60);
});

test("publishBars skips unchanged intervals and remembers the delivered snapshot", () => {
  const store = new BarStore();
  store.applyServerBar("1m", { ...bar(60, 10, 2, true) });
  const minuteBars: Bar[][] = [];
  const secondBars: Bar[][] = [];
  const minute: BarSubscriber = {
    interval: "1m",
    handler: (bars) => minuteBars.push(bars),
  };
  const second: BarSubscriber = {
    interval: "1s",
    handler: (bars) => secondBars.push(bars),
  };
  publishBars(store, [minute, second]);
  assert.equal(minuteBars.length, 1);
  assert.equal(secondBars.length, 1);
  assert.equal(secondBars[0].length, 0);

  // A trade inside the closed 1m window only dirties shorter intervals.
  store.addTrade(62_000, 11, 1);
  publishBars(store, [minute, second]);
  assert.equal(minuteBars.length, 1);
  assert.equal(secondBars.length, 2);

  publishBars(store, [minute, second], true);
  assert.equal(minuteBars.length, 2);
  assert.equal(secondBars.length, 3);
  assert.equal(minute.last, minuteBars[1]);
});

test("barsEqual compares every OHLCV and closed field", () => {
  const left = bar(60, 10, 2, false);
  assert.equal(barsEqual(left, { ...left }), true);
  assert.equal(barsEqual(left, { ...left, close: 11 }), false);
  assert.equal(barsEqual(left, { ...left, volume: 3 }), false);
  assert.equal(barsEqual(left, { ...left, high: 11 }), false);
  assert.equal(barsEqual(left, { ...left, low: 9 }), false);
  assert.equal(barsEqual(left, { ...left, open: 9 }), false);
  assert.equal(barsEqual(left, { ...left, time: 120 }), false);
  assert.equal(barsEqual(left, { ...left, closed: true }), false);
});
