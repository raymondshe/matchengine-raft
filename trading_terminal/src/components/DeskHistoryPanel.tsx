// Per-user fills/orders history with filtering, cursor pagination, CSV export
// and a collapsible debug view of the raw engine event window.
//
// History is intentionally request-based, not live: the table loads when the
// view/tab/filter changes, when a trimmed resync bumps `historyVersion`, and on
// an explicit Refresh click, so a busy order flow never spins the backend or
// flashes the table. Existing rows stay mounted while a refresh is in flight.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { moveTabFocus } from "../lib/a11y";
import {
  downloadCsv,
  fetchDeskOrders,
  fetchDeskTrades,
  filterOrders,
  filterTrades,
  ordersCsv,
  tradesCsv,
  type DeskOrderRow,
  type DeskTradeRow,
  type HistoryProduct,
} from "../lib/deskHistory";
import { formatAmount, formatAmountCompact } from "../lib/format";
import { humanizeDeskError } from "../lib/deskErrors";
import { formatLocalDateTime } from "../lib/time";
import type { SymbolDisplay } from "../lib/symbolFormat";
import {
  formatSymbolPrice,
  formatSymbolQuantity,
  formatSymbolQuote,
} from "../lib/symbolFormat";
import type { DeskEvent } from "../lib/types";

interface Props {
  product: HistoryProduct;
  target: string;
  userId: number;
  symbolLabel: string;
  display: SymbolDisplay;
  events: DeskEvent[];
  cursor: { log_index: number; ordinal: number } | null;
  /** Bumps when the live raw-event tail was trimmed; reload PostgreSQL-backed history. */
  historyVersion?: number;
  paused: boolean;
  togglePause: () => void;
  resetEvents: () => void;
  /** Show the raw engine event stream only when Debug mode is enabled. */
  debug?: boolean;
}

type HistoryTab = "trades" | "orders";

interface PageState<T> {
  rows: T[];
  nextCursor: string | null;
  hasMore: boolean;
  loading: boolean;
  error: string | null;
  scope: string;
}

const EMPTY_TRADES_PAGE: PageState<DeskTradeRow> = {
  rows: [],
  nextCursor: null,
  hasMore: false,
  loading: false,
  error: null,
  scope: "",
};
const EMPTY_ORDERS_PAGE: PageState<DeskOrderRow> = {
  rows: [],
  nextCursor: null,
  hasMore: false,
  loading: false,
  error: null,
  scope: "",
};
// Coalesce bursts of order reports into at most one history refresh per
// window; a live trader's order/fill flow never blanks the table.
function tradeKey(row: DeskTradeRow): string {
  return `${row.id}:${row.orderId}`;
}
function orderKey(row: DeskOrderRow): string {
  return `${row.orderId}:${row.time}`;
}
function mergeUnique<T>(existing: T[], incoming: T[], key: (row: T) => string): T[] {
  if (existing.length === 0) return incoming;
  const seen = new Set(existing.map(key));
  const merged = [...existing];
  for (const row of incoming) {
    const id = key(row);
    if (seen.has(id)) continue;
    seen.add(id);
    merged.push(row);
  }
  return merged;
}

function parseTime(value: string): number | null {
  if (!value) return null;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : null;
}

export function DeskHistoryPanel({
  product,
  target,
  userId,
  symbolLabel,
  display,
  events,
  cursor,
  historyVersion = 0,
  paused,
  togglePause,
  resetEvents,
  debug = false,
}: Props) {
  const [tab, setTab] = useState<HistoryTab>("trades");
  const [tradesState, setTradesState] = useState<PageState<DeskTradeRow>>(EMPTY_TRADES_PAGE);
  const [ordersState, setOrdersState] = useState<PageState<DeskOrderRow>>(EMPTY_ORDERS_PAGE);

  const [side, setSide] = useState<"all" | "BUY" | "SELL">("all");
  const [role, setRole] = useState<"all" | "Maker" | "Taker">("all");
  const [status, setStatus] = useState("all");
  const [query, setQuery] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");

  const scope = `${product}|${target}|${userId}|${from}|${to}`;
  const previousScope = useRef(scope);
  const tradesRef = useRef(tradesState);
  tradesRef.current = tradesState;
  const ordersRef = useRef(ordersState);
  ordersRef.current = ordersState;
  const seqRef = useRef<Record<HistoryTab, number>>({ trades: 0, orders: 0 });
  const abortRef = useRef<Record<HistoryTab, AbortController | null>>({
    trades: null,
    orders: null,
  });

  const load = useCallback(
    async (which: HistoryTab, append: boolean) => {
      const queryScope = `${product}|${target}|${userId}|${from}|${to}`;
      abortRef.current[which]?.abort();
      const controller = new AbortController();
      abortRef.current[which] = controller;
      const requestId = ++seqRef.current[which];

      if (which === "trades") {
        setTradesState((current) =>
          current.scope === queryScope
            ? { ...current, loading: true, error: null }
            : { ...EMPTY_TRADES_PAGE, loading: true, scope: queryScope },
        );
      } else {
        setOrdersState((current) =>
          current.scope === queryScope
            ? { ...current, loading: true, error: null }
            : { ...EMPTY_ORDERS_PAGE, loading: true, scope: queryScope },
        );
      }

      const base = {
        product,
        target,
        userId,
        limit: 100,
        startTime: parseTime(from),
        endTime: parseTime(to),
      };
      try {
        if (which === "trades") {
          const page = await fetchDeskTrades(
            {
              ...base,
              cursor: append ? tradesRef.current.nextCursor : null,
            },
            controller.signal,
          );
          if (controller.signal.aborted || seqRef.current[which] !== requestId) return;
          setTradesState((current) => ({
            rows: append ? mergeUnique(current.rows, page.rows, tradeKey) : page.rows,
            nextCursor: page.nextCursor,
            hasMore: page.hasMore,
            loading: false,
            error: null,
            scope: queryScope,
          }));
        } else {
          const page = await fetchDeskOrders(
            {
              ...base,
              cursor: append ? ordersRef.current.nextCursor : null,
            },
            controller.signal,
          );
          if (controller.signal.aborted || seqRef.current[which] !== requestId) return;
          setOrdersState((current) => ({
            rows: append ? mergeUnique(current.rows, page.rows, orderKey) : page.rows,
            nextCursor: page.nextCursor,
            hasMore: page.hasMore,
            loading: false,
            error: null,
            scope: queryScope,
          }));
        }
      } catch (caught) {
        if (controller.signal.aborted || seqRef.current[which] !== requestId) return;
        const message = humanizeDeskError(caught);
        if (which === "trades") {
          setTradesState((current) => ({ ...current, loading: false, error: message }));
        } else {
          setOrdersState((current) => ({ ...current, loading: false, error: message }));
        }
      }
    },
    [product, target, userId, from, to],
  );

  // A new target/user/date scope discards cached rows; switching between My
  // trades and My orders keeps each tab's cached rows while it refreshes.
  useEffect(() => {
    if (previousScope.current !== scope) {
      previousScope.current = scope;
      abortRef.current.trades?.abort();
      abortRef.current.orders?.abort();
      seqRef.current.trades += 1;
      seqRef.current.orders += 1;
      setTradesState({ ...EMPTY_TRADES_PAGE, scope });
      setOrdersState({ ...EMPTY_ORDERS_PAGE, scope });
    }
    void load(tab, false);
  }, [scope, tab, load, historyVersion]);

  useEffect(
    () => () => {
      abortRef.current.trades?.abort();
      abortRef.current.orders?.abort();
    },
    [],
  );

  const activeState = tab === "trades" ? tradesState : ordersState;
  const trades = tradesState.rows;
  const orders = ordersState.rows;

  const fromMs = parseTime(from);
  const toMs = parseTime(to);
  const filteredTrades = useMemo(
    () => filterTrades(trades, { side, role, query, fromMs, toMs }),
    [trades, side, role, query, fromMs, toMs],
  );
  const filteredOrders = useMemo(
    () => filterOrders(orders, { side, status, query, fromMs, toMs }),
    [orders, side, status, query, fromMs, toMs],
  );

  const exportCsv = () => {
    const content = tab === "trades" ? tradesCsv(filteredTrades) : ordersCsv(filteredOrders);
    downloadCsv(`${symbolLabel.replaceAll("/", "")}-${tab}-${userId}.csv`, content);
  };

  return (
    <div className="desk-history" id="desk-history-panel">
      <div className="history-toolbar">
        <div className="tabs small-tabs" role="tablist" aria-label="My history">
          <button
            id="history-tab-trades"
            type="button"
            role="tab"
            aria-selected={tab === "trades"}
            aria-controls="desk-history-panel"
            tabIndex={tab === "trades" ? 0 : -1}
            className={tab === "trades" ? "active" : ""}
            onClick={() => setTab("trades")}
            onKeyDown={(event) =>
              moveTabFocus(event, 0, 2, (next) => setTab(next === 0 ? "trades" : "orders"))
            }
          >
            My trades
          </button>
          <button
            id="history-tab-orders"
            type="button"
            role="tab"
            aria-selected={tab === "orders"}
            aria-controls="desk-history-panel"
            tabIndex={tab === "orders" ? 0 : -1}
            className={tab === "orders" ? "active" : ""}
            onClick={() => setTab("orders")}
            onKeyDown={(event) =>
              moveTabFocus(event, 1, 2, (next) => setTab(next === 0 ? "trades" : "orders"))
            }
          >
            My orders
          </button>
        </div>
        <div className="history-filters">
          <input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder="Search symbol / id"
            aria-label="Search history"
          />
          <select
            value={side}
            onChange={(event) => setSide(event.target.value as "all" | "BUY" | "SELL")}
            aria-label="Filter by side"
          >
            <option value="all">All sides</option>
            <option value="BUY">Buy</option>
            <option value="SELL">Sell</option>
          </select>
          {tab === "trades" ? (
            <select
              value={role}
              onChange={(event) => setRole(event.target.value as "all" | "Maker" | "Taker")}
              aria-label="Filter by liquidity role"
            >
              <option value="all">All roles</option>
              <option value="Maker">Maker</option>
              <option value="Taker">Taker</option>
            </select>
          ) : (
            <select
              value={status}
              onChange={(event) => setStatus(event.target.value)}
              aria-label="Filter by order status"
            >
              <option value="all">All statuses</option>
              <option value="NEW">NEW</option>
              <option value="PARTIALLY_FILLED">PARTIALLY_FILLED</option>
              <option value="FILLED">FILLED</option>
              <option value="CANCELED">CANCELED</option>
              <option value="REJECTED">REJECTED</option>
              <option value="EXPIRED">EXPIRED</option>
            </select>
          )}
          <input
            type="datetime-local"
            value={from}
            onChange={(event) => setFrom(event.target.value)}
            aria-label="History from time"
          />
          <input
            type="datetime-local"
            value={to}
            onChange={(event) => setTo(event.target.value)}
            aria-label="History to time"
          />
          <button
            type="button"
            className="ghost"
            disabled={activeState.loading}
            onClick={() => void load(tab, false)}
            title="Reload this history from the server"
            aria-label="Refresh history"
          >
            Refresh
          </button>
          <button type="button" className="ghost" onClick={exportCsv}>
            Export CSV
          </button>
        </div>
      </div>
      {activeState.error ? <div className="result-banner bad">{activeState.error}</div> : null}
      {tab === "trades" ? (
        <div className="history-table-scroll">
        <table className="data-table history-table">
          <thead>
            <tr>
              <th>Time</th>
              <th>Symbol</th>
              <th>Side</th>
              <th>Role</th>
              <th className="num">Price</th>
              <th className="num">Qty</th>
              <th className="num">Quote</th>
              <th className="num">Fee</th>
              <th className="num">Realized PnL</th>
              <th>Order</th>
            </tr>
          </thead>
          <tbody>
            {filteredTrades.length === 0 ? (
              <tr>
                <td colSpan={10} className="empty">
                  {activeState.loading ? "Loading fills…" : "No fills match the current filters."}
                </td>
              </tr>
            ) : (
              filteredTrades.map((row) => (
                <tr key={`${row.id}:${row.orderId}`}>
                  <td className="mono muted">{formatLocalDateTime(row.time)}</td>
                  <td>{row.symbol || symbolLabel}</td>
                  <td className={row.side === "BUY" ? "buy" : "sell"}>{row.side}</td>
                  <td>{row.role}</td>
                  <td className="num mono">{formatSymbolPrice(row.price, display)}</td>
                  <td className="num mono">{formatSymbolQuantity(row.qty, display)}</td>
                  <td className="num mono">{formatSymbolQuote(row.quoteQty, display)}</td>
                  <td className="num mono" title={`${row.fee} ${row.feeAsset}`}>
                    {formatAmountCompact(row.fee)} {row.feeAsset}
                  </td>
                  <td className={`num mono ${Number(row.realizedPnl) >= 0 ? "buy" : "sell"}`}>
                    {row.realizedPnl && row.realizedPnl !== "0" ? formatAmount(row.realizedPnl) : "—"}
                  </td>
                  <td className="mono muted" title={row.clientOrderId}>
                    {row.orderId}
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
        </div>
      ) : (
        <div className="history-table-scroll">
        <table className="data-table history-table">
          <thead>
            <tr>
              <th>Time</th>
              <th>Symbol</th>
              <th>Side</th>
              <th>Type</th>
              <th>Status</th>
              <th className="num">Price</th>
              <th className="num">Qty</th>
              <th className="num">Filled</th>
              <th>Client order id</th>
              <th>Order</th>
            </tr>
          </thead>
          <tbody>
            {filteredOrders.length === 0 ? (
              <tr>
                <td colSpan={10} className="empty">
                  {activeState.loading ? "Loading orders…" : "No orders match the current filters."}
                </td>
              </tr>
            ) : (
              filteredOrders.map((row) => (
                <tr key={`${row.orderId}:${row.time}`}>
                  <td className="mono muted">{formatLocalDateTime(row.time)}</td>
                  <td>{row.symbol || symbolLabel}</td>
                  <td className={row.side === "BUY" ? "buy" : "sell"}>{row.side}</td>
                  <td>{row.type}</td>
                  <td>{row.status}</td>
                  <td className="num mono">{formatSymbolPrice(row.price, display)}</td>
                  <td className="num mono">{formatSymbolQuantity(row.qty, display)}</td>
                  <td className="num mono">{formatSymbolQuantity(row.executedQty, display)}</td>
                  <td className="mono muted">{row.clientOrderId}</td>
                  <td className="mono">{row.orderId}</td>
                </tr>
              ))
            )}
          </tbody>
        </table>
        </div>
      )}
      {activeState.hasMore ? (
        <div className="history-more">
          <button
            type="button"
            className="ghost"
            disabled={activeState.loading || !activeState.nextCursor}
            onClick={() => void load(tab, true)}
          >
            {activeState.loading ? "Loading…" : "Load more"}
          </button>
        </div>
      ) : null}
      {debug ? (
        <details className="history-debug">
          <summary className="muted small">
            Raw live event tail (debug) · {events.length} retained
          </summary>
        <div className="muted small">
          Durable fills and orders are loaded from PostgreSQL history; the raw engine tail is live-only.
        </div>
        <div className="event-controls">
          <span className="muted small">
            {cursor ? `cursor ${cursor.log_index}:${cursor.ordinal}` : "waiting for events"}
          </span>
          <button type="button" onClick={togglePause}>
            {paused ? "Resume" : "Pause"}
          </button>
          <button type="button" onClick={resetEvents}>
            Reset
          </button>
        </div>
        <table className="data-table compact">
          <thead>
            <tr>
              <th>Event</th>
              <th>Kind</th>
              <th>Side</th>
              <th className="num">Order</th>
              <th className="num">Price</th>
              <th className="num">Volume</th>
              <th>Reason</th>
            </tr>
          </thead>
          <tbody>
            {events
              .slice(-40)
              .reverse()
              .map((event) => (
                <tr key={`${event.event_id.log_index}:${event.event_id.ordinal}`}>
                  <td className="mono muted">
                    {event.event_id.log_index}:{event.event_id.ordinal}
                  </td>
                  <td>{event.kind}</td>
                  <td className={event.side === "Sell" ? "sell" : "buy"}>{event.side}</td>
                  <td className="mono">{event.order_sequence}</td>
                  <td className="mono">{formatSymbolPrice(event.price, display)}</td>
                  <td className="mono">{formatSymbolQuantity(event.volume, display)}</td>
                  <td className="mono small">{event.reason ?? event.error?.join(", ") ?? ""}</td>
                </tr>
              ))}
          </tbody>
        </table>
        </details>
      ) : null}
    </div>
  );
}
