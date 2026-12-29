// Exchange calendar and regular-session strip for market-hours symbols
// (for example the SPYI/USD ETF spot market). Mirrors the stock-page session
// summary: current status, regular trading hours, next open/close countdown
// and the upcoming holiday / early-close calendar.

import { useEffect, useState } from "react";
import {
  formatMarketTime,
  marketBoundary,
  marketCalendarRows,
  marketCountdown,
  marketHoursLabel,
  marketStatusLabel,
  marketStatusTone,
} from "../lib/marketHours";
import type { DeskTarget } from "../lib/types";

export function MarketHoursBar({ target }: { target: DeskTarget | null }) {
  const hours = target?.marketHours;
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!hours) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [hours]);

  if (!target || !hours) return null;
  const tone = marketStatusTone(hours);
  const status = marketStatusLabel(hours);
  const boundary = marketBoundary(hours);
  const rows = marketCalendarRows(hours);
  const timezone = hours.timezone?.trim() || "UTC";

  return (
    <div
      className={`market-hours-bar ${tone}`}
      role="region"
      aria-label={`${target.label ?? target.id} market hours and calendar`}
      data-market-hours-status={hours.status ?? "unknown"}
      data-market-hours-phase={hours.sessionPhase ?? "unknown"}
    >
      <div className="market-hours-main">
        <span className={`chip ${tone}`}>
          <span className={`dot ${tone}`} />
          {status}
        </span>
        <span className="market-hours-session">
          <span className="muted">Regular session</span>{" "}
          <strong className="mono">{marketHoursLabel(hours)}</strong>
        </span>
        {boundary ? (
          <span className="market-hours-boundary">
            <span className="muted">{boundary.label === "closes" ? "Closes" : "Opens"}</span>{" "}
            <strong className="mono">
              {formatMarketTime(boundary.ts, timezone)} {hours.timezone ? "" : "UTC"}
            </strong>{" "}
            <span className="muted">(in {marketCountdown(boundary.ts, now)})</span>
          </span>
        ) : null}
      </div>
      {rows.length > 0 ? (
        <details className="market-hours-calendar">
          <summary>Market calendar ({rows.length})</summary>
          <div className="market-hours-calendar-popover" role="dialog" aria-label="Market calendar">
            <div className="market-hours-calendar-title">
              Holidays and early closes · {timezone}
            </div>
            <ul>
              {rows.map((row) => (
                <li key={`${row.kind}-${row.date}`}>
                  <span className="mono">{row.date}</span>
                  <span className={row.kind === "holiday" ? "sell" : "warn"}>{row.label}</span>
                </li>
              ))}
            </ul>
          </div>
        </details>
      ) : null}
    </div>
  );
}
