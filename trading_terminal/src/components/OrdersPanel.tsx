// Open orders, parked stops and the fill tape. Cancel is one click; amend
// opens an inline editor (the desk's window.prompt replaced by a form) that
// carries the engine's amend rules: same-price open-volume reductions keep
// time priority, a new price or larger open volume re-inserts under a new
// sequence, and crossing amendments are refused.

import { useEffect, useMemo, useRef, useState } from "react";
import { newClientId } from "../lib/desk";
import type { DeskSnapshot } from "../hooks/useDesk";
import type {
  DeskConditionalOrder,
  DeskEvent,
  DeskOrderEntry,
  DeskPerpPosition,
} from "../lib/types";
import { useMarketFeed } from "../hooks/useMarketFeed";
import { formatAmount } from "../lib/format";
import {
  displayForConfig,
  formatSymbolPrice,
  formatSymbolQuantity,
  formatSymbolQuote,
  type SymbolDisplay,
} from "../lib/symbolFormat";

type Tab = "orders" | "stops" | "positions" | "conditional" | "fills";

export function OrdersPanel({ desk }: { desk: DeskSnapshot }) {
  const [tab, setTab] = useState<Tab>("orders");
  const [amendEntry, setAmendEntry] = useState<DeskOrderEntry | null>(null);
  const state = desk.state;

  const orders = state?.orders.items ?? [];
  const stops = state?.stops.items ?? [];
  const positions = (desk.positions ?? []).filter((entry) => Number(entry.position.size) !== 0);
  const conditionals = desk.conditionals;
  const [tpSl, setTpSl] = useState<DeskPerpPosition | null>(null);
  const display = useMemo(() => displayForConfig(state?.symbol.config ?? null), [state?.symbol.config]);
  const panelRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (tpSl) panelRef.current?.scrollTo({ top: 0, left: 0 });
  }, [tpSl]);

  return (
    <div className="panel orders-panel" ref={panelRef}>
      <div className="panel-head">
        <div className="tabs" role="tablist">
          <button type="button" className={tab === "orders" ? "active" : ""} onClick={() => setTab("orders")}>
            Open orders <span className="count">{state?.orders.total ?? orders.length}</span>
          </button>
          <button type="button" className={tab === "stops" ? "active" : ""} onClick={() => setTab("stops")}>
            Parked stops <span className="count">{stops.length}</span>
          </button>
          {desk.isPerp ? (
            <button type="button" className={tab === "positions" ? "active" : ""} onClick={() => setTab("positions")}>
              Positions <span className="count">{positions.length}</span>
            </button>
          ) : null}
          {desk.isPerp ? (
            <button
              type="button"
              className={tab === "conditional" ? "active" : ""}
              onClick={() => setTab("conditional")}
            >
              Conditional <span className="count">{conditionals.length}</span>
            </button>
          ) : null}
          <button type="button" className={tab === "fills" ? "active" : ""} onClick={() => setTab("fills")}>
            Fills & events <span className="count">{desk.events.length}</span>
          </button>
        </div>
        {tab === "fills" ? (
          <div className="event-controls">
            <span className="muted small">
              {desk.cursor ? `cursor ${desk.cursor.log_index}:${desk.cursor.ordinal}` : "waiting for events"}
            </span>
            <button type="button" onClick={desk.togglePause}>{desk.paused ? "Resume" : "Pause"}</button>
            <button type="button" onClick={desk.resetEvents}>Reset</button>
          </div>
        ) : null}
      </div>

      {tab === "orders" ? (
        <OrdersTable
          entries={orders}
          display={display}
          onCancel={desk.cancelOrder}
          onAmend={setAmendEntry}
          empty="No resting orders"
        />
      ) : null}
      {tab === "stops" ? (
        <OrdersTable
          entries={stops}
          display={display}
          onCancel={desk.cancelOrder}
          onAmend={setAmendEntry}
          empty="No parked stops"
          stops
        />
      ) : null}
      {tab === "conditional" ? (
        <ConditionalsTable
          conditionals={conditionals}
          display={display}
          onCancel={async (entry) => {
            await desk.cancelConditional(entry);
          }}
        />
      ) : null}
      {tab === "positions" ? (
        <>
          {tpSl ? (
            <TpSlEditor
              entry={tpSl}
              display={display}
              onClose={() => setTpSl(null)}
              onPlace={async (entry, triggerKind, triggerPrice) => {
                const size = Number(entry.position.size);
                if (!Number.isFinite(size) || size === 0) {
                  throw new Error("the position is flat");
                }
                await desk.placeConditional({
                  side: size > 0 ? "Sell" : "Buy",
                  leverage: 1,
                  type: "Limit",
                  tif: "GTC",
                  price: triggerPrice,
                  volume: entry.position.size.replace(/^-/, ""),
                  trigger_price: triggerPrice,
                  trigger_kind: triggerKind,
                  reduce_only: true,
                  maker_fee_rate: "0",
                  taker_fee_rate: "0",
                  client_order_id: newClientId(),
                });
              }}
            />
          ) : null}
          <PositionsTable
            positions={positions}
            display={display}
            onTpSl={(entry) => setTpSl(entry)}
            onClose={async (entry) => {
            const size = Number(entry.position.size);
            if (!Number.isFinite(size) || size === 0) return;
            await desk.place({
              side: size > 0 ? "Sell" : "Buy",
              type: "Market",
              tif: "IOC",
              volume: entry.position.size.replace(/^-/, ""),
              volume_unit: "base",
              reduce_only: true,
              leverage: 1,
              maker_fee_rate: "0",
              taker_fee_rate: "0",
            });
          }}
          />
        </>
      ) : null}
      {tab === "fills" ? <FillsTable events={desk.events} /> : null}

      {amendEntry ? (
        <AmendForm
          entry={amendEntry}
          onCancel={() => setAmendEntry(null)}
          onSubmit={async (price, volume) => {
            await desk.amendOrder(amendEntry, price, volume);
            setAmendEntry(null);
          }}
        />
      ) : null}
    </div>
  );
}

function OrdersTable({
  entries,
  display,
  onCancel,
  onAmend,
  empty,
  stops = false,
}: {
  entries: DeskOrderEntry[];
  display: SymbolDisplay;
  onCancel: (entry: DeskOrderEntry) => Promise<unknown>;
  onAmend: (entry: DeskOrderEntry) => void;
  empty: string;
  stops?: boolean;
}) {
  const [pending, setPending] = useState<number | null>(null);
  return (
    <table className="data-table">
      <thead>
        <tr>
          <th>Seq</th>
          <th>Side</th>
          <th className="num">{stops ? "Trigger" : "Price"}</th>
          <th className="num">Volume</th>
          <th className="num">Freeze</th>
          <th className="actions-cell" />
        </tr>
      </thead>
      <tbody>
        {entries.length === 0 ? (
          <tr>
            <td colSpan={6} className="empty">{empty}</td>
          </tr>
        ) : (
          entries.map((entry) => {
            const order = entry.order;
            const freeze = entry.economics?.freeze;
            const amendable = order.live === "Limit";
            return (
              <tr key={`${order.side}-${order.sequence}`} title={typeLabel(order)}>
                <td className="mono">{order.sequence}</td>
                <td className={order.side === "Sell" ? "sell" : "buy"}>{order.side}</td>
                <td className="num mono">{formatSymbolPrice(stops ? order.stop_price : order.price, display)}</td>
                <td className="num mono">{formatSymbolQuantity(order.volume, display)}</td>
                <td className="num mono">{freeze ? `${formatAmount(freeze.amount)} ${freeze.asset}` : "—"}</td>
                <td className="actions-cell">
                  <div className="actions">
                    <button
                      type="button"
                      className="ghost"
                      disabled={pending === order.sequence}
                      onClick={async () => {
                        setPending(order.sequence);
                        try {
                          await onCancel(entry);
                        } catch {
                          // The desk hook surfaces the rejection in the warning banner.
                        } finally {
                          setPending(null);
                        }
                      }}
                    >
                      {pending === order.sequence ? "…" : "Cancel"}
                    </button>
                    {amendable ? <button type="button" onClick={() => onAmend(entry)}>Amend</button> : null}
                  </div>
                </td>
              </tr>
            );
          })
        )}
      </tbody>
    </table>
  );
}

function TpSlEditor({
  entry,
  display,
  onClose,
  onPlace,
}: {
  entry: DeskPerpPosition;
  display: SymbolDisplay;
  onClose: () => void;
  onPlace: (
    entry: DeskPerpPosition,
    triggerKind: "take_profit" | "stop_loss",
    triggerPrice: string,
  ) => Promise<unknown>;
}) {
  const [takeProfit, setTakeProfit] = useState("");
  const [stopLoss, setStopLoss] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const size = Number(entry.position.size);
  const mark = Number(entry.mark?.mark ?? 0);
  const submit = async () => {
    const orders: { kind: "take_profit" | "stop_loss"; price: string }[] = [];
    if (takeProfit.trim()) orders.push({ kind: "take_profit", price: takeProfit.trim() });
    if (stopLoss.trim()) orders.push({ kind: "stop_loss", price: stopLoss.trim() });
    if (orders.length === 0) {
      setError("Enter a take-profit or stop-loss trigger");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      for (const order of orders) {
        await onPlace(entry, order.kind, order.price);
      }
      onClose();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="tp-sl-editor">
      <div className="tp-sl-head">
        <strong>
          TP/SL · {size > 0 ? "Long" : "Short"}{" "}
          {formatSymbolQuantity(entry.position.size.replace(/^-/, ""), display)} @{" "}
          {formatSymbolPrice(entry.position.entry_price, display)}
        </strong>
        <span className="muted small">
          mark {entry.mark?.mark ? formatSymbolPrice(entry.mark.mark, display) : "—"}
        </span>
      </div>
      <div className="tp-sl-fields">
        <label className="line-field">
          <span className="line-label">Take profit</span>
          <input
            value={takeProfit}
            inputMode="decimal"
            placeholder={size > 0 ? "above mark" : "below mark"}
            onChange={(event) => setTakeProfit(event.target.value)}
          />
          <span className="line-unit" />
        </label>
        <label className="line-field">
          <span className="line-label">Stop loss</span>
          <input
            value={stopLoss}
            inputMode="decimal"
            placeholder={size > 0 ? "below mark" : "above mark"}
            onChange={(event) => setStopLoss(event.target.value)}
          />
          <span className="line-unit" />
        </label>
        <div className="tp-sl-actions">
          <button type="button" className="ghost" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <button type="button" className="ghost" onClick={submit} disabled={busy}>
            {busy ? "Placing…" : "Place TP/SL"}
          </button>
        </div>
      </div>
      {error ? <div className="result-banner bad">{error}</div> : null}
      {mark <= 0 ? <div className="muted small">Waiting for a replicated mark.</div> : null}
    </div>
  );
}

function ConditionalsTable({
  conditionals,
  display,
  onCancel,
}: {
  conditionals: DeskConditionalOrder[];
  display: SymbolDisplay;
  onCancel: (entry: DeskConditionalOrder) => Promise<unknown>;
}) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  return (
    <>
      {error ? <div className="result-banner bad">{error}</div> : null}
      <table className="data-table conditionals-table">
        <thead>
          <tr>
            <th>Trigger</th>
            <th>Side</th>
            <th className="num">Size</th>
            <th className="num">Limit</th>
            <th className="num">Trigger price</th>
            <th>Reduce-only</th>
            <th>State</th>
            <th className="actions-cell" />
          </tr>
        </thead>
        <tbody>
          {conditionals.length === 0 ? (
            <tr>
              <td colSpan={8} className="empty">No conditional orders</td>
            </tr>
          ) : (
            conditionals.map((entry) => (
              <tr key={entry.id}>
                <td className={entry.trigger_kind === "take_profit" ? "buy" : "sell"}>
                  {entry.trigger_kind === "take_profit" ? "Take profit" : "Stop loss"}
                </td>
                <td className={entry.side === "buy" ? "buy" : "sell"}>
                  {entry.side === "buy" ? "Buy" : "Sell"}
                </td>
                <td className="num mono" title={formatAmount(entry.volume)}>
                  {formatSymbolQuantity(entry.volume, display)}
                </td>
                <td className="num mono" title={formatAmount(entry.price)}>
                  {formatSymbolPrice(entry.price, display)}
                </td>
                <td className="num mono" title={formatAmount(entry.trigger_price)}>
                  {formatSymbolPrice(entry.trigger_price, display)}
                </td>
                <td>{entry.reduce_only ? "Yes" : "No"}</td>
                <td>
                  <span
                    className={`badge ${
                      entry.state === "pending" ? "warn" : entry.state === "triggered" ? "good" : "neutral"
                    }`}
                  >
                    {entry.state}
                  </span>
                </td>
                <td className="actions-cell">
                  {entry.state === "pending" ? (
                    <button
                      type="button"
                      className="ghost"
                      disabled={busy === entry.id}
                      onClick={async () => {
                        setBusy(entry.id);
                        setError(null);
                        try {
                          await onCancel(entry);
                        } catch (failure) {
                          setError(failure instanceof Error ? failure.message : String(failure));
                        } finally {
                          setBusy(null);
                        }
                      }}
                    >
                      {busy === entry.id ? "…" : "Cancel"}
                    </button>
                  ) : null}
                </td>
              </tr>
            ))
          )}
        </tbody>
      </table>
    </>
  );
}

function PositionsTable({
  positions,
  display,
  onClose,
  onTpSl,
}: {
  positions: DeskPerpPosition[];
  display: SymbolDisplay;
  onClose: (entry: DeskPerpPosition) => Promise<unknown>;
  onTpSl: (entry: DeskPerpPosition) => void;
}) {
  const { symbol } = useMarketFeed();
  const [closing, setClosing] = useState<string | null>(null);
  let totalPnl = 0;
  let totalMargin = 0;
  let marked = false;
  for (const entry of positions) {
    const size = Number(entry.position.size);
    const mark = Number(entry.mark?.mark ?? 0);
    const entryPrice = Number(entry.position.entry_price);
    if (mark > 0) {
      totalPnl += (mark - entryPrice) * size;
      marked = true;
    }
    totalMargin += Number(entry.position.margin);
  }
  return (
    <>
      <div className="positions-summary">
        <span className="muted small">Unrealized PnL</span>
        <span className={`mono ${totalPnl >= 0 ? "buy" : "sell"}`}>
          {marked ? formatSymbolQuote(String(totalPnl), display) : "—"}
        </span>
        <span className="muted small">Margin</span>
        <span className="mono">{formatSymbolQuote(String(totalMargin), display)}</span>
      </div>
      <table className="data-table positions-table">
        <thead>
          <tr>
            <th>Side / size</th>
            <th className="num">Entry</th>
            <th className="num">Mark</th>
            <th className="num">uPnL</th>
            <th className="num">ROE</th>
            <th className="num">Margin</th>
            <th className="num">Liq</th>
            <th className="actions-cell" />
          </tr>
        </thead>
        <tbody>
          {positions.length === 0 ? (
            <tr>
              <td colSpan={8} className="empty">No open positions</td>
            </tr>
          ) : (
            positions.map((entry) => {
              const position = entry.position;
              const size = Number(position.size);
              const mark = Number(entry.mark?.mark ?? 0);
              const entryPrice = Number(position.entry_price);
              const pnl = mark > 0 ? (mark - entryPrice) * size : null;
              const margin = Number(position.margin);
              const roe = pnl !== null && margin > 0 ? (pnl / margin) * 100 : null;
              return (
                <tr key={`${position.user}:${position.instrument}`} title={symbol ?? String(position.instrument)}>
                  <td className={size > 0 ? "buy" : "sell"}>
                    {size > 0 ? "Long" : "Short"}{" "}
                    <span className="mono muted" title={formatAmount(position.size)}>
                      {formatSymbolQuantity(position.size.replace(/^-/, ""), display)}
                    </span>
                  </td>
                  <td className="num mono" title={formatAmount(position.entry_price)}>
                    {formatSymbolPrice(position.entry_price, display)}
                  </td>
                  <td className="num mono" title={entry.mark?.mark ? formatAmount(entry.mark.mark) : undefined}>
                    {entry.mark?.mark ? formatSymbolPrice(entry.mark.mark, display) : "—"}
                  </td>
                  <td className={`num mono ${pnl === null ? "muted" : pnl >= 0 ? "buy" : "sell"}`}>
                    {pnl === null ? "—" : formatSymbolQuote(String(pnl), display)}
                  </td>
                  <td className={`num mono ${roe === null ? "muted" : roe >= 0 ? "buy" : "sell"}`}>
                    {roe === null ? "—" : `${roe.toFixed(2)}%`}
                  </td>
                  <td className="num mono" title={formatAmount(position.margin)}>
                    {formatSymbolQuote(position.margin, display)}
                  </td>
                  <td className="num mono" title={formatAmount(position.liquidation_price)}>
                    {formatSymbolPrice(position.liquidation_price, display)}
                  </td>
                  <td className="actions-cell">
                    <div className="actions">
                    <button
                      type="button"
                      className="ghost"
                      onClick={() => onTpSl(entry)}
                      title="Attach take-profit and stop-loss conditionals"
                    >
                      TP/SL
                    </button>
                    <button
                      type="button"
                      className="ghost"
                      disabled={closing === `${position.user}:${position.instrument}`}
                      title="Close at market (reduce-only)"
                      onClick={async () => {
                        const key = `${position.user}:${position.instrument}`;
                        setClosing(key);
                        try {
                          await onClose(entry);
                        } catch {
                          // The desk hook surfaces the rejection in the warning banner.
                        } finally {
                          setClosing(null);
                        }
                      }}
                    >
                      {closing === `${position.user}:${position.instrument}` ? "…" : "Close"}
                    </button>
                    </div>
                  </td>
                </tr>
              );
            })
          )}
        </tbody>
      </table>
    </>
  );
}

function FillsTable({ events }: { events: DeskEvent[] }) {
  const visible = events.slice(-100).reverse();
  return (
    <table className="data-table">
      <thead>
        <tr>
          <th>Event</th>
          <th>Kind</th>
          <th>Side</th>
          <th className="num">Order</th>
          <th className="num">Price</th>
          <th className="num">Volume</th>
          <th className="num">Fees</th>
          <th>Reason</th>
        </tr>
      </thead>
      <tbody>
        {visible.length === 0 ? (
          <tr>
            <td colSpan={8} className="empty">No events in the retained window</td>
          </tr>
        ) : (
          visible.map((event) => (
            <tr key={`${event.event_id.log_index}:${event.event_id.ordinal}`}>
              <td className="mono muted">{event.event_id.log_index}:{event.event_id.ordinal}</td>
              <td>
                <span className={`badge ${event.kind === "fill" ? "good" : event.kind === "rejected" ? "bad" : event.kind === "cancelled" || event.kind === "expired" ? "warn" : "neutral"}`}>
                  {event.kind}
                </span>
              </td>
              <td className={event.side === "Sell" ? "sell" : "buy"}>{event.side}</td>
              <td className="num mono">{event.order_sequence}</td>
              <td className="num mono">{event.price}</td>
              <td className="num mono">{event.volume}</td>
              <td className="num small">
                {event.kind === "fill"
                  ? `t ${event.taker_fee} ${event.taker_fee_asset ?? ""} / m ${event.maker_fee} ${event.maker_fee_asset ?? ""}`
                  : "—"}
              </td>
              <td className="mono small">{event.reason ?? event.error?.join(", ") ?? ""}</td>
            </tr>
          ))
        )}
      </tbody>
    </table>
  );
}

function AmendForm({
  entry,
  onCancel,
  onSubmit,
}: {
  entry: DeskOrderEntry;
  onCancel: () => void;
  onSubmit: (price: string | null, volume: string | null) => Promise<void>;
}) {
  const [price, setPrice] = useState("");
  const [volume, setVolume] = useState("");
  const [busy, setBusy] = useState(false);
  return (
    <form
      className="amend-form"
      onSubmit={async (event) => {
        event.preventDefault();
        if (!price.trim() && !volume.trim()) return;
        setBusy(true);
        try {
          await onSubmit(price.trim() || null, volume.trim() || null);
        } catch {
          // Keep the form open so the operator can correct the rejection;
          // the desk hook surfaces it in the warning banner.
        } finally {
          setBusy(false);
        }
      }}
    >
      <span className="muted small">
        Amend order {entry.order.sequence} ({entry.order.side} {entry.order.volume} @ {entry.order.price}) — leave a
        field blank to keep it
      </span>
      <input placeholder={`New price (${entry.order.price})`} value={price} inputMode="decimal" onChange={(event) => setPrice(event.target.value)} />
      <input placeholder={`New volume (${entry.order.volume})`} value={volume} inputMode="decimal" onChange={(event) => setVolume(event.target.value)} />
      <button type="submit" className="primary" disabled={busy}>{busy ? "Amending…" : "Amend"}</button>
      <button type="button" className="ghost" onClick={onCancel}>Close</button>
    </form>
  );
}

function typeLabel(order: DeskOrderEntry["order"]): string {
  const bits: string[] = [order.live];
  const tif = typeof order.tif === "string" ? order.tif : Object.keys(order.tif ?? {})[0];
  if (tif && tif !== "GTC") bits.push(tif);
  if (order.post_only) bits.push("post-only");
  if (order.display_volume && order.display_volume !== "0") bits.push(`iceberg ${order.display_volume}`);
  if (order.stop_price && order.stop_price !== "0") bits.push(`stop ${order.stop_price}`);
  return bits.join(" · ") || "—";
}
