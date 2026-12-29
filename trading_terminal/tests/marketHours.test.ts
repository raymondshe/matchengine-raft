// Spot market-hours presentation and session refresh tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  formatMarketTime,
  marketBoundary,
  marketCalendarRows,
  marketCountdown,
  marketHoursLabel,
  marketStatusLabel,
  marketStatusTone,
  nextCatalogRefreshAt,
  nextMarketTransitionTs,
} from "../src/lib/marketHours";
import { phaseBlockedBanner, phaseBlocksTrading } from "../src/lib/marketPhase";
import type { MarketHours } from "../src/lib/types";

const hours = (overrides: Partial<MarketHours> = {}): MarketHours => ({
  timezone: "America/New_York",
  weekdays: ["Mon", "Tue", "Wed", "Thu", "Fri"],
  openTime: "09:30",
  closeTime: "16:00",
  holidays: ["2026-12-25", "2027-01-01"],
  earlyCloses: [{ date: "2026-11-27", closeTime: "13:00" }],
  status: "open",
  sessionPhase: "regular",
  nextOpenTs: Date.UTC(2026, 11, 30, 14, 30),
  nextCloseTs: Date.UTC(2026, 11, 29, 21, 0),
  ...overrides,
});

test("market hours labels, status, tone and boundary pick the right side", () => {
  const open = hours();
  assert.equal(marketHoursLabel(open), "09:30–16:00 America/New_York");
  assert.equal(marketStatusLabel(open), "Market open");
  assert.equal(marketStatusTone(open), "good");
  assert.deepEqual(marketBoundary(open), {
    label: "closes",
    ts: open.nextCloseTs,
  });

  const before = hours({ status: "closed", sessionPhase: "before_open" });
  assert.equal(marketStatusLabel(before), "Pre-open");
  assert.equal(marketStatusTone(before), "warn");
  assert.deepEqual(marketBoundary(before), {
    label: "opens",
    ts: before.nextOpenTs,
  });
  assert.equal(
    marketStatusLabel(hours({ status: "closed", sessionPhase: "after_close" })),
    "After-hours",
  );
  assert.equal(
    marketStatusLabel(hours({ status: "closed", sessionPhase: "weekend" })),
    "Weekend · closed",
  );
  assert.equal(
    marketStatusLabel(hours({ status: "closed", sessionPhase: "holiday" })),
    "Holiday · closed",
  );
  assert.equal(marketStatusLabel(null), "Market status");
  assert.equal(marketHoursLabel(null), "—");
  assert.equal(marketBoundary(null), null);
  assert.equal(marketBoundary(hours({ nextCloseTs: 0 })), null);
});

test("market calendar rows merge holidays and early closes in date order", () => {
  assert.deepEqual(marketCalendarRows(hours()), [
    { date: "2026-11-27", kind: "early_close", label: "Early close 13:00", closeTime: "13:00" },
    { date: "2026-12-25", kind: "holiday", label: "Closed" },
    { date: "2027-01-01", kind: "holiday", label: "Closed" },
  ]);
  assert.deepEqual(marketCalendarRows(null), []);
});

test("market countdown and exchange timezone formatting are stable", () => {
  assert.equal(marketCountdown(10_000, 0), "10s");
  assert.equal(marketCountdown(120_000, 0), "2m");
  assert.equal(marketCountdown(3_660_000, 0), "1h 1m");
  assert.equal(marketCountdown(90_000_000, 0), "1d 1h");
  assert.equal(marketCountdown(null, 0), "—");
  assert.equal(formatMarketTime(Date.UTC(2026, 11, 29, 14, 30), "America/New_York"), "2026-12-29 09:30");
  assert.equal(formatMarketTime(Date.UTC(2026, 6, 6, 13, 30), "America/New_York"), "2026-07-06 09:30");
  assert.equal(formatMarketTime(null, "UTC"), "—");
});

test("next market transition and catalog refresh pick the earliest future boundary", () => {
  const now = Date.UTC(2026, 11, 29, 14, 0);
  const open = hours({ nextCloseTs: now + 5_000 });
  const before = hours({ status: "closed", sessionPhase: "before_open", nextOpenTs: now + 3_000 });
  const past = hours({
    status: "closed",
    sessionPhase: "before_open",
    nextOpenTs: now - 1_000,
  });
  assert.equal(nextMarketTransitionTs(open, now), now + 5_000);
  assert.equal(nextMarketTransitionTs(before, now), now + 3_000);
  assert.equal(nextMarketTransitionTs(past, now), null);
  assert.equal(nextMarketTransitionTs(null, now), null);
  assert.equal(
    nextCatalogRefreshAt([{ marketHours: open }, { marketHours: before }, {}], now),
    now + 3_000,
  );
  assert.equal(nextCatalogRefreshAt([{ marketHours: past }], now), null);
});

test("closed market phase renders an actionable next-open banner", () => {
  const now = Date.UTC(2026, 11, 29, 12, 0);
  const closed = hours({
    status: "closed",
    sessionPhase: "holiday",
    nextOpenTs: now + 3_600_000,
  });
  assert.equal(phaseBlocksTrading("closed"), true);
  const banner = phaseBlockedBanner("closed", false, closed) ?? "";
  assert.match(banner, /Market closed/);
  assert.match(banner, /09:30–16:00 America\/New_York/);
  assert.match(banner, /New orders and amends are disabled/);
  assert.match(banner, /open orders can still be cancelled/);
  assert.match(banner, /Next open/);
});
