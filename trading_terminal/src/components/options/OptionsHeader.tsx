// Chain-first header: underlying price/ATM IV, expiry tabs, time to expiry and
// the strike filters. Filters only affect the chain; the selected contract
// remains in the ticket.

import { useMemo } from "react";
import { countdown, expiryLabel, expiryTabLabel, ivLabel, usd } from "../../lib/optionFormat";

interface Props {
  underlying: string;
  quoteAsset: string;
  underlyings: string[];
  onUnderlying: (underlying: string) => void;
  underlyingPrice: string | null;
  atmIv: string | null;
  expiries: number[];
  expiry: number | "all";
  onExpiry: (expiry: number | "all") => void;
  window: number;
  onWindow: (window: number) => void;
  minStrike: string;
  maxStrike: string;
  onMinStrike: (value: string) => void;
  onMaxStrike: (value: string) => void;
  markHealthy: boolean;
  markAgeMs: number | null;
  privateLive: boolean;
  /** True while the chain snapshot is last-good after a failed refresh. */
  chainDegraded?: boolean;
  chainRetryInMs?: number | null;
  chainCircuitOpen?: boolean;
  chainLastGoodAt?: number | null;
  now: number;
}

export function OptionsHeader({
  underlying,
  quoteAsset,
  underlyings,
  onUnderlying,
  underlyingPrice,
  atmIv,
  expiries,
  expiry,
  onExpiry,
  window,
  onWindow,
  minStrike,
  maxStrike,
  onMinStrike,
  onMaxStrike,
  markHealthy,
  markAgeMs,
  privateLive,
  chainDegraded = false,
  chainRetryInMs = null,
  chainCircuitOpen = false,
  chainLastGoodAt = null,
  now,
}: Props) {
  const activeExpiry = expiry === "all" ? null : expiry;
  const timeLeft = useMemo(
    () => (activeExpiry ? countdown(activeExpiry, now) : "all expiries"),
    [activeExpiry, now],
  );
  const price = Number(underlyingPrice ?? 0);
  const chainRetrySeconds =
    chainRetryInMs !== null && Number.isFinite(chainRetryInMs)
      ? Math.max(1, Math.ceil(chainRetryInMs / 1_000))
      : null;
  const chainTitle = chainDegraded
    ? [
        chainLastGoodAt !== null
          ? `Showing last good chain snapshot from ${new Date(chainLastGoodAt).toISOString()}`
          : "Waiting for a chain snapshot",
        chainCircuitOpen
          ? "automatic retries backed off to 30s"
          : chainRetrySeconds !== null
            ? `next retry in ${chainRetrySeconds}s`
            : "",
      ]
        .filter(Boolean)
        .join("; ")
    : undefined;

  return (
    <div className="options-header panel">
      <h1 className="sr-only">Options trading workspace</h1>
      <div className="options-underlying">
        <div className="options-underlying-main">
          <span className="options-underlying-pair">
            {underlying}/{quoteAsset}
          </span>
          <strong className="mono options-underlying-price">
            {Number.isFinite(price) && price > 0 ? usd(price) : "—"}
          </strong>
          <span className="muted small">index</span>
        </div>
        <div className="options-underlying-meta">
          <span>
            ATM IV <strong className="mono">{atmIv ? ivLabel(atmIv) : "—"}</strong>
          </span>
          <span>
            Expiry <strong className="mono">{activeExpiry ? expiryLabel(activeExpiry) : "all"}</strong>
          </span>
          <span>
            Time left <strong className="mono">{timeLeft}</strong>
          </span>
        </div>
        {underlyings.length > 1 ? (
          <select
            className="options-underlying-select"
            value={underlying}
            onChange={(event) => onUnderlying(event.target.value)}
            aria-label="Underlying"
          >
            {underlyings.map((code) => (
              <option key={code} value={code}>
                {code}
              </option>
            ))}
          </select>
        ) : null}
        {chainDegraded ? (
          <span
            className={`chip ${chainCircuitOpen ? "bad" : "warn"} options-mark-chip`}
            title={chainTitle}
            data-options-chain-chip="degraded"
          >
            <span className={`dot ${chainCircuitOpen ? "bad" : "warn"}`} />
            {chainRetrySeconds !== null
              ? `chain degraded · retry ${chainRetrySeconds}s`
              : chainCircuitOpen
                ? "chain degraded · backoff 30s"
                : "chain degraded"}
          </span>
        ) : null}
        <span className={`chip ${markHealthy ? "good" : "warn"} options-mark-chip`}>
          <span className={`dot ${markHealthy ? "good" : "warn"}`} />
          {markHealthy
            ? markAgeMs !== null && markAgeMs > 5000
              ? `mark ${Math.round(markAgeMs / 1000)}s old`
              : "mark live"
            : "mark unavailable"}
        </span>
        <span className={`chip ${privateLive ? "good" : "warn"} options-mark-chip`}>
          <span className={`dot ${privateLive ? "good" : "warn"}`} />
          {privateLive ? "private live" : "polling"}
        </span>
      </div>

      <div className="options-expiry-row">
        <div className="options-expiry-tabs" role="tablist" aria-label="Expiry">
          <button
            type="button"
            role="tab"
            aria-selected={expiry === "all"}
            className={expiry === "all" ? "active" : ""}
            onClick={() => onExpiry("all")}
          >
            All
          </button>
          {expiries.map((ts) => (
            <button
              key={ts}
              type="button"
              role="tab"
              aria-selected={expiry === ts}
              className={expiry === ts ? "active" : ""}
              onClick={() => onExpiry(ts)}
              title={expiryLabel(ts)}
            >
              {expiryTabLabel(ts)}
            </button>
          ))}
        </div>
        <div className="options-filters">
          <label>
            Around ATM
            <select value={window} onChange={(event) => onWindow(Number(event.target.value))}>
              <option value={5}>±5</option>
              <option value={10}>±10</option>
              <option value={20}>±20</option>
              <option value={50}>±50</option>
              <option value={0}>All</option>
            </select>
          </label>
          <label>
            Strike min
            <input
              value={minStrike}
              inputMode="decimal"
              placeholder="—"
              onChange={(event) => onMinStrike(event.target.value)}
            />
          </label>
          <label>
            Strike max
            <input
              value={maxStrike}
              inputMode="decimal"
              placeholder="—"
              onChange={(event) => onMaxStrike(event.target.value)}
            />
          </label>
        </div>
      </div>
    </div>
  );
}
