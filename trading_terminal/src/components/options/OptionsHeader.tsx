// Chain-first header: underlying price/ATM IV, expiry tabs, time to expiry and
// the strike filters. Filters only affect the chain; the selected contract
// remains in the ticket.

import { useMemo } from "react";
import { moveTabFocus } from "../../lib/a11y";
import { formatLocalDateTime } from "../../lib/time";
import { countdown, expiryLabel, expiryTabLabel, ivLabel, usd } from "../../lib/optionFormat";
import type { OptionLifecycleStatus } from "../../lib/historicalOptions";

export interface OptionExpiryStatus {
  status: OptionLifecycleStatus;
  trading: boolean;
  label: string | null;
}

interface Props {
  underlying: string;
  quoteAsset: string;
  underlyings: string[];
  onUnderlying: (underlying: string) => void;
  underlyingPrice: string | null;
  atmIv: string | null;
  expiries: number[];
  /** Per-expiry lifecycle status; non-trading tabs are marked and blocked. */
  expiryStatuses?: Map<number, OptionExpiryStatus>;
  expiry: number | "all";
  onExpiry: (expiry: number | "all") => void;
  window: number;
  onWindow: (window: number) => void;
  minStrike: string;
  maxStrike: string;
  onMinStrike: (value: string) => void;
  onMaxStrike: (value: string) => void;
  contractSearch: string;
  onContractSearch: (value: string) => void;
  searchResults: Array<{ contract: number; label: string }>;
  onPickContract: (contract: number) => void;
  favoritesOnly: boolean;
  favoriteCount: number;
  onFavoritesOnly: (value: boolean) => void;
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
  expiryStatuses,
  expiry,
  onExpiry,
  window,
  onWindow,
  minStrike,
  maxStrike,
  onMinStrike,
  onMaxStrike,
  contractSearch,
  onContractSearch,
  searchResults,
  onPickContract,
  favoritesOnly,
  favoriteCount,
  onFavoritesOnly,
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
  const activeExpiryStatus =
    activeExpiry !== null ? expiryStatuses?.get(activeExpiry) : undefined;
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
          ? `Showing last good chain snapshot from ${formatLocalDateTime(chainLastGoodAt)}`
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
            {activeExpiryStatus && !activeExpiryStatus.trading && activeExpiryStatus.label ? (
              <span
                className="badge warn expiry-meta-badge"
                data-expiry-status={activeExpiryStatus.status}
              >
                {activeExpiryStatus.label}
              </span>
            ) : null}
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
            id="options-expiry-tab-all"
            type="button"
            role="tab"
            aria-selected={expiry === "all"}
            aria-controls="options-chain-panel"
            tabIndex={expiry === "all" ? 0 : -1}
            className={expiry === "all" ? "active" : ""}
            onClick={() => onExpiry("all")}
            onKeyDown={(event) =>
              moveTabFocus(event, 0, expiries.length + 1, (next) =>
                onExpiry(next === 0 ? "all" : expiries[next - 1]),
              )
            }
          >
            All
          </button>
          {expiries.map((ts, index) => {
            const meta = expiryStatuses?.get(ts);
            const nonTrading = meta !== undefined && !meta.trading;
            const title = nonTrading && meta?.label
              ? `${expiryLabel(ts)} · ${meta.label} — new risk unavailable`
              : expiryLabel(ts);
            return (
              <button
                key={ts}
                id={`options-expiry-tab-${ts}`}
                type="button"
                role="tab"
                aria-selected={expiry === ts}
                aria-controls="options-chain-panel"
                tabIndex={expiry === ts ? 0 : -1}
                aria-label={
                  nonTrading && meta?.label
                    ? `${expiryTabLabel(ts)} ${meta.label}`
                    : expiryTabLabel(ts)
                }
                className={`${expiry === ts ? "active" : ""} ${nonTrading ? "non-trading" : ""}`.trim()}
                data-expiry-status={meta?.status}
                data-expiry-trading={meta ? String(meta.trading) : undefined}
                onClick={() => onExpiry(ts)}
                onKeyDown={(event) =>
                  moveTabFocus(event, index + 1, expiries.length + 1, (next) =>
                    onExpiry(next === 0 ? "all" : expiries[next - 1]),
                  )
                }
                title={title}
              >
                {expiryTabLabel(ts)}
                {nonTrading && meta?.label ? (
                  <span className="expiry-status-badge">{meta.label}</span>
                ) : null}
              </button>
            );
          })}
        </div>
        <div className="options-filters">
          <label className="options-contract-search">
            Find contract
            <input
              value={contractSearch}
              list="options-contract-search-list"
              aria-label="Find option contract"
              placeholder="symbol / strike / id"
              onChange={(event) => {
                const value = event.target.value;
                onContractSearch(value);
                const match = searchResults.find((result) => result.label === value);
                if (match) onPickContract(match.contract);
              }}
              onKeyDown={(event) => {
                if (event.key === "Enter" && searchResults[0]) {
                  event.preventDefault();
                  onPickContract(searchResults[0].contract);
                } else if (event.key === "Escape" && contractSearch) {
                  event.preventDefault();
                  onContractSearch("");
                }
              }}
            />
            <datalist id="options-contract-search-list">
              {searchResults.map((result) => (
                <option key={result.contract} value={result.label} />
              ))}
            </datalist>
          </label>
          <button
            type="button"
            className={`chip-button options-favorites-filter ${favoritesOnly ? "active" : ""}`}
            aria-pressed={favoritesOnly}
            title="Show only favorite strikes for this underlying"
            onClick={() => onFavoritesOnly(!favoritesOnly)}
          >
            ★ Favorites{favoriteCount > 0 ? ` (${favoriteCount})` : ""}
          </button>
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
