// Binance-style contract strip: mark, index, funding countdown, 24h change
// and range/volume, plus replicated open interest. Values come from the public
// `@markPrice@1s` stream and the market-data history endpoint, never from the
// private perp-mark HTTP API.

import { useEffect, useState } from "react";
import { use24hStats } from "../hooks/use24hStats";
import { useMarketFeed } from "../hooks/useMarketFeed";
import { formatAmount } from "../lib/format";
import { resolvePerpOpenInterest } from "../lib/contractStats";
import { formatSymbolPrice, type SymbolDisplay } from "../lib/symbolFormat";

function fundingPercent(rate: string | undefined): string {
  if (rate === undefined || rate === null || rate === "") return "—";
  const value = Number(rate);
  if (!Number.isFinite(value)) return "—";
  return `${(value * 100).toFixed(4)}%`;
}

function countdown(target: number | undefined, now: number): string {
  if (!target || !Number.isFinite(target)) return "--:--:--";
  const remaining = Math.max(0, target - now);
  const total = Math.floor(remaining / 1000);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  return `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

function numberPrice(value: number | null | undefined, display: SymbolDisplay): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  return formatSymbolPrice(String(value), display);
}

function compact(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "—";
  const magnitude = Math.abs(value);
  if (magnitude >= 1_000_000_000) return `${(value / 1_000_000_000).toFixed(2)}B`;
  if (magnitude >= 1_000_000) return `${(value / 1_000_000).toFixed(2)}M`;
  if (magnitude >= 1_000) return `${(value / 1_000).toFixed(2)}K`;
  return value.toLocaleString("en-US", { maximumFractionDigits: 2 });
}

function signedPercent(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "—";
  const sign = value >= 0 ? "+" : "";
  return `${sign}${value.toFixed(2)}%`;
}

export function ContractStats({
  openInterest,
  display,
  debug = false,
}: {
  openInterest?: string | null;
  display: SymbolDisplay;
  debug?: boolean;
}) {
  const { markPrice, symbol } = useMarketFeed();
  const day = use24hStats(symbol);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);

  const mark = markPrice?.p;
  const index = markPrice?.i;
  const rate = markPrice?.r !== undefined && markPrice.r !== "" ? Number(markPrice.r) : Number.NaN;
  const healthy = markPrice ? markPrice.healthy !== false : false;
  const sources = markPrice?.sources ?? [];
  const age = markPrice?.E ? Math.max(0, now - markPrice.E) : null;
  const resolvedOpenInterest = resolvePerpOpenInterest(
    openInterest,
    markPrice?.openInterest,
  );
  const oiBase = resolvedOpenInterest !== null ? Number(resolvedOpenInterest) : null;
  const oiUsdt = oiBase !== null && Number.isFinite(oiBase) && mark
    ? oiBase * Number(mark)
    : null;
  const change = day.changePct;

  return (
    <div className="contract-strip" aria-label="Perpetual contract stats">
      <div className="contract-item contract-mark">
        <span className="contract-label">Mark Price</span>
        <strong className="contract-value mark" title={mark ? formatAmount(mark) : undefined}>
          {formatSymbolPrice(mark, display)}
        </strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">Index Price</span>
        <strong className="contract-value" title={index ? formatAmount(index) : undefined}>
          {formatSymbolPrice(index, display)}
        </strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">
          Funding / <span className="mono">{countdown(markPrice?.T, now)}</span>
        </span>
        <strong className={`contract-value ${rate > 0 ? "buy" : rate < 0 ? "sell" : ""}`}>
          {fundingPercent(markPrice?.r)}
        </strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">24h Change</span>
        <strong className={`contract-value ${change === null ? "" : change >= 0 ? "buy" : "sell"}`}>
          {signedPercent(change)}
        </strong>
      </div>
      <div className="contract-item contract-day-secondary">
        <span className="contract-label">24h High</span>
        <strong className="contract-value">{numberPrice(day.high, display)}</strong>
      </div>
      <div className="contract-item contract-day-secondary">
        <span className="contract-label">24h Low</span>
        <strong className="contract-value">{numberPrice(day.low, display)}</strong>
      </div>
      <div className="contract-item contract-day-secondary">
        <span className="contract-label">24h Vol (USDT)</span>
        <strong className="contract-value">{compact(day.volumeQuote)}</strong>
      </div>
      <div
        className="contract-item contract-day-secondary"
        title={oiBase !== null ? `${formatAmount(resolvedOpenInterest ?? "0")} base` : undefined}
      >
        <span className="contract-label">Open Interest</span>
        <strong className="contract-value">{compact(oiUsdt)} USDT</strong>
      </div>
      <span
        className={`chip contract-health ${markPrice ? (healthy ? "good" : "warn") : "warn"}`}
        title={
          debug
            ? sources.length
              ? `index sources: ${sources.join(" · ")}`
              : "waiting for the mark stream"
            : undefined
        }
      >
        <span className={`dot ${markPrice ? (healthy ? "good" : "warn") : "warn"}`} />
        {markPrice
          ? healthy
            ? age !== null && age > 5000
              ? `mark ${Math.round(age / 1000)}s old`
              : "mark live"
            : "mark halted"
          : "mark connecting"}
      </span>
    </div>
  );
}
