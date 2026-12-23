// Order book ladder, anchored on the spread like the reference terminal.
//
// The asks and bids are two independently anchored halves: the asks fill
// upwards from the spread (best ask immediately above the mid row) and the
// bids fill downwards from it (best bid immediately below). Each half gets an
// equal share of the body height, so the spread row sits in the vertical
// middle of the panel even when one side is thin or empty, and a deep ladder
// clips its worst levels rather than pushing the mid row off centre.
//
// Each row paints its cumulative depth bar from the right, summed from the
// spread outward, and clicking a level fills the ticket price.

import { useEffect, useMemo, useState } from "react";
import {
  bookBadgeLabel,
  bookEmptyMessage,
  type BookView,
  type Bbo,
} from "../lib/book";
import {
  parseStoredChoice,
  readStorage,
  TERMINAL_BOOK_BUCKET_KEY,
  TERMINAL_BOOK_TOTAL_KEY,
  writeStorage,
} from "../lib/persistence";
import {
  addDecimalStrings,
  floorDecimalToStep,
  midDecimalStrings,
  multiplyDecimalStrings,
  subtractDecimalStrings,
} from "../lib/decimal";
import { formatAmount } from "../lib/format";
import {
  formatSymbolPrice,
  formatSymbolQuantity,
  formatSymbolQuote,
  priceBucketStep,
  type SymbolDisplay,
} from "../lib/symbolFormat";

interface Props {
  debug?: boolean;
  book: BookView;
  bbo: Bbo;
  note: string;
  quoteAsset: string;
  baseAsset: string;
  /** Symbol-defined price/quantity precision. */
  display: SymbolDisplay;
  lastTrade: { price: string; side: "BUY" | "SELL" | null } | null;
  onPrice: (price: string) => void;
}

interface Row {
  price: string;
  size: string;
  cumulative: string;
  quoteCumulative: string;
}

/**
 * Cumulative size from the spread outward, in spread→deep order. The exchange
 * feed sends both sides best-price-first, so one pass suffices; the caller
 * reverses the ask rows for display.
 */
function precisionOptions(
  display: SymbolDisplay,
): { value: string; label: string }[] {
  const tick = display.priceTick?.trim() ?? "";
  if (!tick) return [];
  const values = [1, 10, 100, 1000]
    .map((factor) => priceBucketStep(tick, factor))
    .filter((value): value is string => Boolean(value))
    .filter((value) => Number(value) > 0);
  const seen = new Set<string>();
  return values
    .filter((value) => {
      if (seen.has(value)) return false;
      seen.add(value);
      return true;
    })
    .map((value) => ({ value, label: formatAmount(value) }));
}

/** Group levels into exact price buckets, preserving best-price-first order. */
function aggregate(levels: [string, string][], bucket: string): [string, string][] {
  if (!bucket.trim()) return levels;
  const grouped = new Map<string, string>();
  for (const [price, size] of levels) {
    const key = floorDecimalToStep(price, bucket);
    if (key === null) continue;
    grouped.set(key, addDecimalStrings(grouped.get(key) ?? "0", size));
  }
  return [...grouped].map(([price, size]) => [price, size]);
}

function withCumulative(levels: [string, string][]): Row[] {
  let running = "0";
  let quoteRunning = "0";
  return levels.map(([price, size]) => {
    running = addDecimalStrings(running, size);
    quoteRunning = addDecimalStrings(
      quoteRunning,
      multiplyDecimalStrings(price, size),
    );
    return { price, size, cumulative: running, quoteCumulative: quoteRunning };
  });
}

export function OrderBook({
  debug = false,
  book,
  bbo,
  note,
  quoteAsset,
  baseAsset,
  display,
  lastTrade,
  onPrice,
}: Props) {
  const options = useMemo(() => precisionOptions(display), [display]);
  const [bucket, setBucket] = useState(
    () => readStorage(TERMINAL_BOOK_BUCKET_KEY) ?? options[0]?.value ?? "",
  );
  const [totalMode, setTotalMode] = useState<"base" | "quote">(() =>
    parseStoredChoice(readStorage(TERMINAL_BOOK_TOTAL_KEY), ["base", "quote"] as const, "base"),
  );
  useEffect(() => {
    writeStorage(TERMINAL_BOOK_BUCKET_KEY, bucket);
  }, [bucket]);
  useEffect(() => {
    writeStorage(TERMINAL_BOOK_TOTAL_KEY, totalMode);
  }, [totalMode]);
  const effectiveBucket = options.some((option) => option.value === bucket)
    ? bucket
    : options[0]?.value ?? "";
  const asksRaw = aggregate(book.asks, effectiveBucket);
  const bidsRaw = aggregate(book.bids, effectiveBucket);

  // Display order: worst ask at the top, best ask nearest the spread.
  const askRows = withCumulative(asksRaw);
  const asks = [...askRows].reverse();
  // Display order: best bid nearest the spread, worst at the bottom.
  const bids = withCumulative(bidsRaw);

  const spread =
    bbo.bid !== null && bbo.ask !== null
      ? subtractDecimalStrings(bbo.ask, bbo.bid)
      : null;
  const mid =
    bbo.bid !== null && bbo.ask !== null ? midDecimalStrings(bbo.bid, bbo.ask) : null;
  const maxCumulative = Math.max(
    Number(bids.at(-1)?.cumulative ?? 0),
    Number(askRows.at(-1)?.cumulative ?? 0),
    0,
  );
  const hasLevels = bidsRaw.length > 0 || asksRaw.length > 0;
  const badgeLabel = bookBadgeLabel(book, bbo);
  const badgeTone =
    badgeLabel === "live"
      ? "good"
      : badgeLabel === "stale"
        ? "warn"
        : "neutral";

  const levelRow = (row: Row, side: "bid" | "ask") => {
    const sideLabel = side === "ask" ? "Ask" : "Bid";
    const actionLabel = side === "ask" ? "Sell" : "Buy";
    return (
      <tr
        key={`${side}-${row.price}`}
        className={`level ${side}`}
        onClick={() => onPrice(row.price)}
        title={`${actionLabel} ${baseAsset} at ${formatSymbolPrice(row.price, display)}`}
        aria-label={`${sideLabel} ${formatSymbolPrice(row.price, display)}, size ${formatSymbolQuantity(row.size, display)}, ${totalMode === "base" ? "total" : "notional"} ${totalMode === "base" ? formatSymbolQuantity(row.cumulative, display) : formatSymbolQuote(row.quoteCumulative, display)}. Click to fill the ${actionLabel.toLowerCase()} price.`}
      >
        <td className="num">
          <button
            type="button"
            className="book-price-button"
            onClick={(event) => {
              event.stopPropagation();
              onPrice(row.price);
            }}
            aria-label={`Fill ${actionLabel.toLowerCase()} price ${formatSymbolPrice(row.price, display)}`}
          >
            <span className="book-side-tag" aria-hidden="true">
              {side === "ask" ? "ASK" : "BID"}
            </span>
            {formatSymbolPrice(row.price, display)}
          </button>
        </td>
        <td className="num">{formatSymbolQuantity(row.size, display)}</td>
        <td
          className="num cum"
          style={
            {
              "--depth": `${maxCumulative > 0 ? Math.min(100, (Number(row.cumulative) / maxCumulative) * 100).toFixed(1) : "0"}%`,
            } as React.CSSProperties
          }
        >
          {totalMode === "base"
            ? formatSymbolQuantity(row.cumulative, display)
            : formatSymbolQuote(row.quoteCumulative, display)}
        </td>
      </tr>
    );
  };

  const side = (rows: Row[], kind: "ask" | "bid") => (
    <div className={`book-side ${kind === "ask" ? "asks" : "bids"}`}>
      {rows.length ? (
        <table className="book-table">
          <colgroup>
            <col className="c-price" />
            <col className="c-size" />
            <col className="c-total" />
          </colgroup>
          <tbody>{rows.map((row) => levelRow(row, kind))}</tbody>
        </table>
      ) : null}
    </div>
  );

  return (
    <div className="panel book-panel">
      <div className="panel-head">
        <h2>Order book</h2>
        <div className="book-tools">
          {options.length ? (
            <label className="book-precision">
              <span className="muted small">Precision</span>
              <select
                value={effectiveBucket}
                onChange={(event) => setBucket(event.target.value)}
                aria-label="Price precision"
              >
                {options.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
            </label>
          ) : null}
          <button
            type="button"
            className="chip-button book-total-toggle"
            onClick={() => setTotalMode((mode) => (mode === "base" ? "quote" : "base"))}
            title="Toggle cumulative Total between base size and quote notional"
          >
            Total: {totalMode === "base" ? baseAsset : quoteAsset}
          </button>
          <span className={`badge ${badgeTone}`}>{badgeLabel}</span>
        </div>
      </div>
      <div className="book-head">
        <span className="num">Price ({quoteAsset})</span>
        <span className="num">Size ({baseAsset})</span>
        <span className="num">
          {totalMode === "base" ? `Total (${baseAsset})` : `Notional (${quoteAsset})`}
        </span>
      </div>
      <div className="book-body">
        {side(asks, "ask")}
        <div className="book-mid">
          <span className={`mid-price ${lastTrade?.side === "SELL" ? "sell" : lastTrade?.side === "BUY" ? "buy" : ""}`}>
            {lastTrade ? formatSymbolPrice(lastTrade.price, display) : "—"}
          </span>
          <span className="spread-meta">
            {spread !== null && mid !== null
              ? `spread ${formatSymbolPrice(spread, display)} · mid ${formatSymbolPrice(mid, display)}`
              : lastTrade
                ? "last trade"
                : ""}
          </span>
        </div>
        {side(bids, "bid")}
      </div>
      {!hasLevels ? (
        <div className={`book-empty${book.stale ? " warn" : ""}`}>
          {bookEmptyMessage(book, bbo)}
        </div>
      ) : null}
      {debug ? (
        <div className={`book-note${book.stale ? " warn" : ""}`}>
          {note} {book.source ? `source ${book.source}` : ""}{" "}
          {book.lastUpdateId !== null ? `lastUpdateId ${book.lastUpdateId}` : ""}
        </div>
      ) : null}
    </div>
  );
}
