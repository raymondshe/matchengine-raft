// Two-sided option chain. Calls sit left of the sticky strike column and puts
// right, matching the Binance layout. Price cells are the buy/sell affordance:
// an ask click selects Buy, a bid click selects Sell.
//
// The body is windowed: only the rows intersecting the viewport (plus a small
// overscan) are mounted, while spacer rows preserve the scroll height. A
// 500-strike chain therefore keeps the DOM at a few dozen rows while the
// sticky header and strike column stay put.

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { OptionChainRow, OptionSide } from "../../lib/options";
import {
  expiryTabLabel,
  greek,
  optionSideLabel,
  ivLabel,
  sideIv,
  usdCompact,
} from "../../lib/optionFormat";
import {
  formatSymbolPrice,
  formatSymbolQuantity,
  type SymbolDisplay,
} from "../../lib/symbolFormat";
import {
  chainRowAllowsNewRisk,
  chainRowLifecycle,
  optionExpiryBadgeLabel,
} from "../../lib/historicalOptions";

interface Props {
  rows: OptionChainRow[];
  expiry: number | "all";
  window: number;
  minStrike: string;
  maxStrike: string;
  underlyingPrice: number | null;
  selectedContract: number | null;
  /** The focused contract with live BBO patched from the contract feed. */
  liveRow?: OptionChainRow | null;
  side: OptionSide;
  positions: Map<number, string>;
  /** Contract price/quantity precision for strikes and premiums. */
  display: SymbolDisplay;
  /** Clock used to resolve lifecycle cutoffs/expiry status. */
  now: number;
  onSelect: (row: OptionChainRow, side: OptionSide, price?: string) => void;
  onReveal: () => void;
}

interface StrikePair {
  strike: string;
  value: number;
  expiryTs: number;
  call?: OptionChainRow;
  put?: OptionChainRow;
}

const ROW_HEIGHT = 29;
const OVERSCAN = 8;

function toNumber(value: string): number {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : 0;
}

function positionText(size: string | undefined, display: SymbolDisplay): string {
  if (!size) return "";
  const negative = size.trim().startsWith("-");
  const formatted = formatSymbolQuantity(size, display);
  if (formatted === "—" || formatted === "0") return "";
  return `${negative ? "" : "+"}${formatted}`;
}

export function OptionsChain({
  rows,
  expiry,
  window,
  minStrike,
  maxStrike,
  underlyingPrice,
  selectedContract,
  liveRow,
  side,
  positions,
  display,
  now,
  onSelect,
  onReveal,
}: Props) {
  const strikes = useMemo(() => {
    const grouped = new Map<string, StrikePair>();
    for (const row of rows) {
      if (expiry !== "all" && row.expiryTs !== expiry) continue;
      // In the All view the same strike repeats across expiries; key by both
      // so a later expiry cannot overwrite an earlier call/put.
      const key = `${row.expiryTs}:${row.strike}`;
      const entry = grouped.get(key) ?? {
        strike: row.strike,
        value: toNumber(row.strike),
        expiryTs: row.expiryTs,
      };
      if (row.option_side === "CALL") entry.call = row;
      else entry.put = row;
      grouped.set(key, entry);
    }
    return [...grouped.values()].sort(
      (a, b) => a.expiryTs - b.expiryTs || a.value - b.value,
    );
  }, [rows, expiry]);

  const atmIndex = useMemo(() => {
    if (strikes.length === 0) return -1;
    const index = underlyingPrice && Number.isFinite(underlyingPrice) && underlyingPrice > 0
      ? underlyingPrice
      : strikes[Math.floor(strikes.length / 2)].value;
    let best = 0;
    let distance = Number.POSITIVE_INFINITY;
    strikes.forEach((entry, position) => {
      const next = Math.abs(entry.value - index);
      if (next < distance) {
        distance = next;
        best = position;
      }
    });
    return best;
  }, [strikes, underlyingPrice]);

  const visible = useMemo(() => {
    const min = minStrike.trim() ? Number(minStrike) : Number.NEGATIVE_INFINITY;
    const max = maxStrike.trim() ? Number(maxStrike) : Number.POSITIVE_INFINITY;
    let filtered = strikes.filter(
      (entry) =>
        entry.value >= (Number.isFinite(min) ? min : Number.NEGATIVE_INFINITY) &&
        entry.value <= (Number.isFinite(max) ? max : Number.POSITIVE_INFINITY),
    );
    if (window > 0 && atmIndex >= 0) {
      const center = strikes[atmIndex];
      const centerIndex = filtered.findIndex(
        (entry) => entry.expiryTs === center.expiryTs && entry.strike === center.strike,
      );
      if (centerIndex >= 0) {
        filtered = filtered.slice(
          Math.max(0, centerIndex - window),
          centerIndex + window + 1,
        );
      }
    }
    return filtered;
  }, [strikes, atmIndex, minStrike, maxStrike, window]);

  const atmVisibleIndex = useMemo(() => {
    if (atmIndex < 0 || strikes.length === 0) return -1;
    const key = `${strikes[atmIndex].expiryTs}:${strikes[atmIndex].strike}`;
    return visible.findIndex((entry) => `${entry.expiryTs}:${entry.strike}` === key);
  }, [visible, strikes, atmIndex]);

  const selectedVisible = useMemo(
    () =>
      selectedContract !== null &&
      visible.some(
        (entry) =>
          entry.call?.contract === selectedContract || entry.put?.contract === selectedContract,
      ),
    [visible, selectedContract],
  );

  const atmKey =
    atmIndex >= 0 && strikes[atmIndex]
      ? `${strikes[atmIndex].expiryTs}:${strikes[atmIndex].strike}`
      : null;

  // ---- virtualization ----
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const [viewportHeight, setViewportHeight] = useState(560);
  const [scrollTop, setScrollTop] = useState(0);
  const scrollFrame = useRef(0);
  const lastAutoKey = useRef("");

  useEffect(() => {
    const element = scrollRef.current;
    if (!element) return;
    const observer = new ResizeObserver((entries) => {
      const height = entries[0]?.contentRect.height ?? 0;
      if (height > 0) setViewportHeight(height);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useEffect(
    () => () => {
      if (scrollFrame.current) cancelAnimationFrame(scrollFrame.current);
    },
    [],
  );

  const onScroll = useCallback((event: React.UIEvent<HTMLDivElement>) => {
    const top = event.currentTarget.scrollTop;
    if (scrollFrame.current) return;
    scrollFrame.current = requestAnimationFrame(() => {
      scrollFrame.current = 0;
      setScrollTop(top);
    });
  }, []);

  // First paint and filter changes land on the ATM row. A repeated data poll
  // with the same shape does not move the user's scroll position.
  useLayoutEffect(() => {
    const element = scrollRef.current;
    if (!element || atmVisibleIndex < 0) return;
    const key = `${expiry}:${visible.length}:${atmVisibleIndex}:${window}:${minStrike}:${maxStrike}`;
    if (lastAutoKey.current === key) return;
    lastAutoKey.current = key;
    element.scrollTop = Math.max(0, atmVisibleIndex * ROW_HEIGHT - element.clientHeight / 2);
    setScrollTop(element.scrollTop);
  }, [expiry, visible.length, atmVisibleIndex, window, minStrike, maxStrike]);

  const jumpToAtm = useCallback(() => {
    const element = scrollRef.current;
    if (!element || atmVisibleIndex < 0) return;
    element.scrollTop = Math.max(0, atmVisibleIndex * ROW_HEIGHT - element.clientHeight / 2);
    setScrollTop(element.scrollTop);
  }, [atmVisibleIndex]);

  const start = Math.max(0, Math.floor(scrollTop / ROW_HEIGHT) - OVERSCAN);
  const end = Math.min(
    visible.length,
    start + Math.ceil(viewportHeight / ROW_HEIGHT) + OVERSCAN * 2,
  );
  const topPad = start * ROW_HEIGHT;
  const bottomPad = (visible.length - end) * ROW_HEIGHT;
  const rendered = visible.slice(start, end);

  return (
    <div className="panel options-chain-panel">
      <div className="options-chain-head">
        <div>
          <h2>Option chain</h2>
          <span className="muted small">
            {visible.length} strike{visible.length === 1 ? "" : "s"} · calls left / puts right
            {visible.length > 0 ? ` · ${rendered.length} rendered` : ""}
          </span>
        </div>
        <div className="options-chain-legend">
          <span className="mono buy">Bid → Sell</span>
          <span className="mono sell">Ask → Buy</span>
          <button type="button" className="ghost options-atm-jump" onClick={jumpToAtm}>
            ATM
          </button>
        </div>
      </div>

      {selectedContract !== null && !selectedVisible ? (
        <div className="options-hidden-selected">
          Selected contract is hidden by the current filters.
          <button type="button" onClick={onReveal}>
            Reveal
          </button>
        </div>
      ) : null}

      <div ref={scrollRef} className="options-chain-scroll" onScroll={onScroll}>
        <table
          className="options-chain"
          role="grid"
          aria-label="Option chain"
          aria-rowcount={visible.length + 2}
        >
          <colgroup>
            <col className="oc-oi" />
            <col className="oc-delta" />
            <col className="oc-premium" />
            <col className="oc-mark" />
            <col className="oc-premium" />
            <col className="oc-pos" />
            <col className="oc-strike" />
            <col className="oc-pos" />
            <col className="oc-premium" />
            <col className="oc-mark" />
            <col className="oc-premium" />
            <col className="oc-delta" />
            <col className="oc-oi" />
          </colgroup>
          <thead>
            <tr className="options-side-head">
              <th colSpan={6} className="calls">CALLS</th>
              <th className="strike-head">STRIKE</th>
              <th colSpan={6} className="puts">PUTS</th>
            </tr>
            <tr>
              <th className="num">OI / Vol</th>
              <th className="num">Δ</th>
              <th className="num">Ask / IV</th>
              <th className="num mark-col">Mark / IV</th>
              <th className="num">Bid / IV</th>
              <th className="num">Pos</th>
              <th className="strike-col">Strike</th>
              <th className="num">Pos</th>
              <th className="num">Bid / IV</th>
              <th className="num mark-col">Mark / IV</th>
              <th className="num">Ask / IV</th>
              <th className="num">Δ</th>
              <th className="num">OI / Vol</th>
            </tr>
          </thead>
          <tbody>
            {topPad > 0 ? <SpacerRow height={topPad} /> : null}
            {visible.length === 0 ? (
              <tr>
                <td colSpan={13} className="empty">
                  No listed strikes for this expiry and filter.
                </td>
              </tr>
            ) : (
              rendered.map((entry, index) => {
                const call = livePrices(entry.call, liveRow);
                const put = livePrices(entry.put, liveRow);
                const isAtm = `${entry.expiryTs}:${entry.strike}` === atmKey;
                const selected =
                  call?.contract === selectedContract || put?.contract === selectedContract;
                const row = call ?? put;
                const rowLifecycle = row ? chainRowLifecycle(row, now) : null;
                const rowTradable = row ? chainRowAllowsNewRisk(row, now) : false;
                const callTradable = call ? chainRowAllowsNewRisk(call, now) : false;
                const putTradable = put ? chainRowAllowsNewRisk(put, now) : false;
                return (
                  <tr
                    key={`${entry.expiryTs}:${entry.strike}`}
                    className={`${isAtm ? "atm" : ""} ${selected ? "selected" : ""} ${row && !rowTradable ? "non-trading" : ""}`.trim()}
                    tabIndex={0}
                    aria-selected={selected}
                    aria-rowindex={start + index + 1}
                    data-trading-status={row?.tradingStatus ?? undefined}
                    data-row-lifecycle={rowLifecycle ?? undefined}
                    onClick={() => row && onSelect(row, side, row.mark)}
                    onKeyDown={(event) => {
                      if (!row) return;
                      if (event.key === "b" || event.key === "B") {
                        event.preventDefault();
                        onSelect(row, "Buy", row.ask);
                      } else if (event.key === "s" || event.key === "S") {
                        event.preventDefault();
                        onSelect(row, "Sell", row.bid);
                      } else if (event.key === "Enter" || event.key === " ") {
                        event.preventDefault();
                        onSelect(row, side, row.mark);
                      }
                    }}
                  >
                    <td className="num muted oi-cell" title={call ? `OI ${usdCompact(call.openInterest)} · Vol ${usdCompact(call.volume)}` : undefined}>
                      <span>{call ? usdCompact(call.openInterest) : "—"}</span>
                      {call ? <span className="oi-volume">{usdCompact(call.volume)}</span> : null}
                    </td>
                    <td className="num muted">{call ? greek(call.greeks.delta) : "—"}</td>
                    {call ? (
                      <>
                        <PriceCell row={call} kind="ask" tradable={callTradable} onSelect={onSelect} display={display} />
                        <PriceCell row={call} kind="mark" tradable={callTradable} onSelect={onSelect} display={display} />
                        <PriceCell row={call} kind="bid" tradable={callTradable} onSelect={onSelect} display={display} />
                      </>
                    ) : (
                      <EmptyCells count={3} />
                    )}
                    <td className="num mono pos-cell">{positionText(call ? positions.get(call.contract) : undefined, display)}</td>
                    <td className="strike-cell" onClick={() => row && onSelect(row, side, row.mark)}>
                      <span className="mono">{formatSymbolPrice(entry.strike, display)}</span>
                      {expiry === "all" ? (
                        <span className="strike-expiry">{expiryTabLabel(entry.expiryTs)}</span>
                      ) : null}
                      {isAtm ? <span className="atm-badge">ATM</span> : null}
                      {row && !rowTradable && rowLifecycle ? (
                        <span className="halted-badge" data-row-halted="true">
                          {optionExpiryBadgeLabel(rowLifecycle)}
                        </span>
                      ) : null}
                    </td>
                    <td className="num mono pos-cell">{positionText(put ? positions.get(put.contract) : undefined, display)}</td>
                    {put ? (
                      <>
                        <PriceCell row={put} kind="bid" tradable={putTradable} onSelect={onSelect} display={display} />
                        <PriceCell row={put} kind="mark" tradable={putTradable} onSelect={onSelect} display={display} />
                        <PriceCell row={put} kind="ask" tradable={putTradable} onSelect={onSelect} display={display} />
                      </>
                    ) : (
                      <EmptyCells count={3} />
                    )}
                    <td className="num muted">{put ? greek(put.greeks.delta) : "—"}</td>
                    <td className="num muted oi-cell" title={put ? `OI ${usdCompact(put.openInterest)} · Vol ${usdCompact(put.volume)}` : undefined}>
                      <span>{put ? usdCompact(put.openInterest) : "—"}</span>
                      {put ? <span className="oi-volume">{usdCompact(put.volume)}</span> : null}
                    </td>
                  </tr>
                );
              })
            )}
            {bottomPad > 0 ? <SpacerRow height={bottomPad} /> : null}
          </tbody>
        </table>
      </div>
      {expiry === "all" && strikes.length > 0 ? (
        <div className="options-chain-note muted small">
          All expiries are shown in one scroll. Choose an expiry tab to focus one series.
        </div>
      ) : null}
    </div>
  );
}

function livePrices(
  row: OptionChainRow | undefined,
  live: OptionChainRow | null | undefined,
): OptionChainRow | undefined {
  if (!row || !live || row.contract !== live.contract) return row;
  return { ...row, bid: live.bid, ask: live.ask, mark: live.mark || row.mark };
}

function SpacerRow({ height }: { height: number }) {
  return (
    <tr className="options-spacer" aria-hidden="true">
      <td colSpan={13} style={{ height, padding: 0, border: 0 }} />
    </tr>
  );
}

function EmptyCells({ count }: { count: number }) {
  return (
    <>
      {Array.from({ length: count }, (_, index) => (
        <td key={index} className="num muted">—</td>
      ))}
    </>
  );
}

function PriceCell({
  row,
  kind,
  tradable,
  display,
  onSelect,
}: {
  row: OptionChainRow;
  kind: "bid" | "mark" | "ask";
  tradable: boolean;
  display: SymbolDisplay;
  onSelect: (row: OptionChainRow, side: OptionSide, price?: string) => void;
}) {
  const price = kind === "bid" ? row.bid : kind === "ask" ? row.ask : row.mark;
  const iv =
    kind === "bid"
      ? sideIv(price, row.bidIv)
      : kind === "ask"
        ? sideIv(price, row.askIv)
        : Number(price) > 0
          ? row.iv
          : null;
  const clickable = tradable && kind !== "mark" && Number(price) > 0;
  const side: OptionSide = kind === "ask" ? "Buy" : "Sell";
  return (
    <td
      className={`num premium-cell ${kind === "mark" ? "mark-col" : ""} ${clickable ? `clickable ${side === "Buy" ? "sell" : "buy"}` : ""}`}
      onClick={(event) => {
        if (!clickable) return;
        event.stopPropagation();
        onSelect(row, side, price);
      }}
      title={`${optionSideLabel(row.option_side)} ${side} ${price} · IV ${ivLabel(iv, row.greeks.delta)}`}
    >
      <span className="premium">{Number(price) > 0 ? formatSymbolPrice(price, display) : "—"}</span>
      <span className="iv">{ivLabel(iv, row.greeks.delta)}</span>
    </td>
  );
}
