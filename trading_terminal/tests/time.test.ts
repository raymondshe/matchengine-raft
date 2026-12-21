// Local-time display and chart timezone-shift tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  formatChartTick,
  formatChartTime,
  formatContractDate,
  formatLocalDate,
  formatLocalDateTime,
  formatLocalTime,
  toChartTime,
} from "../src/lib/time";

test("chart timestamps shift by the local UTC offset for local axis labels", () => {
  // 2026-12-21T00:34:00Z in a UTC+8 local timezone (shift +8h).
  const shift = 8 * 3600;
  const local = toChartTime(1_797_813_240, shift);
  assert.equal(local, 1_797_842_040);
  assert.equal(formatChartTick(local, 3), "08:34");
  assert.equal(formatChartTick(local, 4), "08:34:00");
  assert.equal(formatChartTick(local, 2), "21");
  assert.equal(formatChartTick(local, 1, "en-US"), "Dec");
  assert.equal(formatChartTick(local, 0), "2026");
  assert.equal(formatChartTime(local), "2026-12-21 08:34:00");
  assert.equal(formatChartTime(1_797_813_240), "2026-12-21 00:34:00");
});

test("local table timestamps use local calendar fields without a UTC suffix", () => {
  const ms = Date.UTC(2026, 11, 21, 0, 34, 5);
  const date = new Date(ms);
  const pad = (value: number) => String(value).padStart(2, "0");
  const expectedDate = `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
  const expectedTime = `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  assert.equal(formatLocalDate(ms), expectedDate);
  assert.equal(formatLocalTime(ms), expectedTime);
  assert.equal(formatLocalDateTime(ms), `${expectedDate} ${expectedTime}`);
  assert.doesNotMatch(formatLocalDateTime(ms), /UTC|GMT/);
  assert.equal(formatLocalDateTime(null), "—");
  assert.equal(formatLocalTime(0), "—");
});

test("option contract expiry dates stay UTC calendar dates", () => {
  // 2026-12-25T00:00:00Z is the QQQ-261225 expiry date in every timezone.
  assert.equal(formatContractDate(1_798_156_800_000), "2026-12-25");
  assert.equal(formatContractDate(0), "—");
});
