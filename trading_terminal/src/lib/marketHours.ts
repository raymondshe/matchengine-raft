// Exchange market-hours and calendar presentation shared by the terminal
// header strip, ticket banner and tests.

import type { MarketHours } from "./types";

export interface MarketCalendarRow {
  date: string;
  kind: "holiday" | "early_close";
  label: string;
  closeTime?: string;
}

export function marketHoursLabel(hours: MarketHours | null | undefined): string {
  if (!hours) return "—";
  const open = hours.openTime?.trim() || "—";
  const close = hours.closeTime?.trim() || "—";
  const timezone = hours.timezone?.trim() || "UTC";
  return `${open}–${close} ${timezone}`;
}

export function marketStatusLabel(hours: MarketHours | null | undefined): string {
  if (!hours) return "Market status";
  if (hours.status === "open") return "Market open";
  switch ((hours.sessionPhase ?? "").trim().toLowerCase()) {
    case "before_open":
      return "Pre-open";
    case "after_close":
      return "After-hours";
    case "weekend":
      return "Weekend · closed";
    case "holiday":
      return "Holiday · closed";
    default:
      return "Market closed";
  }
}

export function marketStatusTone(hours: MarketHours | null | undefined): "good" | "warn" {
  return hours?.status === "open" ? "good" : "warn";
}

export function marketBoundary(
  hours: MarketHours | null | undefined,
): { label: "opens" | "closes"; ts: number } | null {
  if (!hours) return null;
  if (hours.status === "open") {
    return typeof hours.nextCloseTs === "number" && hours.nextCloseTs > 0
      ? { label: "closes", ts: hours.nextCloseTs }
      : null;
  }
  return typeof hours.nextOpenTs === "number" && hours.nextOpenTs > 0
    ? { label: "opens", ts: hours.nextOpenTs }
    : null;
}

export function marketCalendarRows(hours: MarketHours | null | undefined): MarketCalendarRow[] {
  if (!hours) return [];
  const rows: MarketCalendarRow[] = [];
  for (const date of hours.holidays ?? []) {
    rows.push({ date, kind: "holiday", label: "Closed" });
  }
  for (const early of hours.earlyCloses ?? []) {
    rows.push({
      date: early.date,
      kind: "early_close",
      label: `Early close ${early.closeTime}`,
      closeTime: early.closeTime,
    });
  }
  rows.sort((left, right) =>
    left.date === right.date
      ? left.kind.localeCompare(right.kind)
      : left.date.localeCompare(right.date),
  );
  return rows;
}

export function marketCountdown(targetTs: number | null | undefined, now: number): string {
  if (!targetTs || !Number.isFinite(targetTs)) return "—";
  const remaining = Math.max(0, targetTs - now);
  const total = Math.floor(remaining / 1000);
  const days = Math.floor(total / 86400);
  const hours = Math.floor((total % 86400) / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m`;
  return `${total}s`;
}

/** Next instant at which this market's open/closed status changes. */
export function nextMarketTransitionTs(
  hours: MarketHours | null | undefined,
  now: number = Date.now(),
): number | null {
  if (!hours) return null;
  const ts = hours.status === "open" ? hours.nextCloseTs : hours.nextOpenTs;
  return typeof ts === "number" && Number.isFinite(ts) && ts > now ? ts : null;
}

/** Earliest market session boundary across the catalog, for refresh scheduling. */
export function nextCatalogRefreshAt(
  targets: readonly { marketHours?: MarketHours | null }[],
  now: number = Date.now(),
): number | null {
  let next: number | null = null;
  for (const target of targets) {
    const ts = nextMarketTransitionTs(target.marketHours, now);
    if (ts !== null && (next === null || ts < next)) next = ts;
  }
  return next;
}

function pad(value: string): string {
  return value.padStart(2, "0");
}

/** Format an instant in the exchange's market timezone, e.g. `2026-12-29 09:30`. */
export function formatMarketTime(
  ts: number | null | undefined,
  timezone: string | null | undefined,
): string {
  if (!ts || !Number.isFinite(ts) || ts <= 0) return "—";
  const zone = timezone?.trim() || "UTC";
  try {
    const parts = new Intl.DateTimeFormat("en-US", {
      timeZone: zone,
      year: "numeric",
      month: "2-digit",
      day: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    }).formatToParts(new Date(ts));
    const value = (type: string) => parts.find((part) => part.type === type)?.value ?? "";
    const hour = value("hour") === "24" ? "00" : value("hour");
    return `${value("year")}-${pad(value("month"))}-${pad(value("day"))} ${pad(hour)}:${pad(value("minute"))}`;
  } catch {
    const date = new Date(ts);
    return `${date.getFullYear()}-${pad(String(date.getMonth() + 1))}-${pad(String(date.getDate()))} ${pad(
      String(date.getHours()),
    )}:${pad(String(date.getMinutes()))}`;
  }
}
