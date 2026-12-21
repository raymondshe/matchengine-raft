// One local-time formatter for tables, history, notifications, wallet rows and
// charts so the terminal never displays UTC/GMT labels to a local-time user.
// Options expiry/contract dates remain UTC calendar dates because the expiry
// date is part of the contract symbol (for example QQQ-261225-690-C).

function pad(value: number): string {
  return String(value).padStart(2, "0");
}

function validMs(ms: number | null | undefined): ms is number {
  return Boolean(ms && Number.isFinite(ms) && ms > 0);
}

export function formatLocalTime(ms: number | null | undefined): string {
  if (!validMs(ms)) return "—";
  const date = new Date(ms);
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export function formatLocalDateTime(ms: number | null | undefined): string {
  if (!validMs(ms)) return "—";
  const date = new Date(ms);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(
    date.getHours(),
  )}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export function formatLocalDate(ms: number | null | undefined): string {
  if (!validMs(ms)) return "—";
  const date = new Date(ms);
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** UTC calendar date for an options contract expiry/symbol. */
export function formatContractDate(ms: number | null | undefined): string {
  if (!validMs(ms)) return "—";
  const date = new Date(ms);
  return `${date.getUTCFullYear()}-${pad(date.getUTCMonth() + 1)}-${pad(date.getUTCDate())}`;
}

/**
 * Lightweight Charts treats UTCTimestamp values as UTC and its built-in time
 * scale/crosshair formatters render UTC. Shift epoch seconds by the browser's
 * current local UTC offset before handing them to the chart so its time axis
 * (including day boundaries) and crosshair display local wall-clock time, the
 * same way Binance displays its klines in the user's local timezone.
 */
export function localChartShiftSeconds(nowMs = Date.now()): number {
  return -new Date(nowMs).getTimezoneOffset() * 60;
}

export function toChartTime(
  seconds: number,
  shiftSeconds = localChartShiftSeconds(),
): number {
  return seconds + shiftSeconds;
}

/** Crosshair label for a shifted chart timestamp (UTC fields are local wall clock). */
export function formatChartTime(shiftedSeconds: unknown): string {
  if (typeof shiftedSeconds !== "number" || !Number.isFinite(shiftedSeconds)) return "";
  const date = new Date(shiftedSeconds * 1000);
  return `${date.getUTCFullYear()}-${pad(date.getUTCMonth() + 1)}-${pad(date.getUTCDate())} ${pad(
    date.getUTCHours(),
  )}:${pad(date.getUTCMinutes())}:${pad(date.getUTCSeconds())}`;
}

/** Time-axis tick label for a shifted chart timestamp (UTC fields are local wall clock). */
export function formatChartTick(
  shiftedSeconds: unknown,
  tickMarkType: number,
  locale = "en-US",
): string | null {
  if (typeof shiftedSeconds !== "number" || !Number.isFinite(shiftedSeconds)) return null;
  const date = new Date(shiftedSeconds * 1000);
  switch (tickMarkType) {
    case 0:
      return String(date.getUTCFullYear());
    case 1:
      return date.toLocaleString(locale || "en-US", {
        month: "short",
        timeZone: "UTC",
      });
    case 2:
      return String(date.getUTCDate());
    case 3:
      return `${pad(date.getUTCHours())}:${pad(date.getUTCMinutes())}`;
    case 4:
      return `${pad(date.getUTCHours())}:${pad(date.getUTCMinutes())}:${pad(date.getUTCSeconds())}`;
    default:
      return null;
  }
}
