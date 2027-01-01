// Open orders, parked stops and the fill tape. Cancel is one click; amend
// opens an inline editor (the desk's window.prompt replaced by a form) that
// carries the engine's amend rules: same-price open-volume reductions keep
// time priority, a new price or larger open volume re-inserts under a new
// sequence, and crossing amendments are refused.

import { useEffect, useMemo, useRef, useState } from "react";
import { moveTabFocus } from "../lib/a11y";
import { newClientId } from "../lib/desk";
import { humanizeDeskError } from "../lib/deskErrors";
import { isMultipleOfStep } from "../lib/decimal";
import { perpPriceBandError } from "../lib/orderValidation";
import { tpSlPrice, type TpSlTriggerKind } from "../lib/positionTpsl";
import type { PendingDeskOrder } from "../lib/orderTracking";
import { DeskHistoryPanel } from "./DeskHistoryPanel";
import { ocoPairsToRemove } from "../lib/stateFreshness";
import type { DeskSnapshot, PendingAmendOverlay } from "../hooks/useDesk";
import type {
  DeskConditionalOrder,
  DeskConditionalResult,
  DeskOrderEntry,
  DeskPerpPosition,
} from "../lib/types";
import { useMarketFeed } from "../hooks/useMarketFeed";
import { formatAmount } from "../lib/format";
import {
  estimateDerivativeEconomics,
  estimateSpotFreeze,
  findDerivativeMeta,
  type DerivativeEconomicsMeta,
} from "../lib/deskFreeze";
import type { SymbolConfig } from "../lib/types";
import {
  displayForConfig,
  formatSymbolPrice,
  formatSymbolQuantity,
  formatSymbolQuote,
  type SymbolDisplay,
} from "../lib/symbolFormat";

type Tab = "orders" | "stops" | "positions" | "conditional" | "history";

const OCO_STORAGE_KEY = "matchengine-terminal-oco-pairs";

function readOcoPairs(): Record<string, string> {
  try {
    const raw = window.localStorage.getItem(OCO_STORAGE_KEY);
    const parsed = raw ? JSON.parse(raw) : {};
    return parsed && typeof parsed === "object" ? (parsed as Record<string, string>) : {};
  } catch {
    return {};
  }
}

function writeOcoPairs(pairs: Record<string, string>): void {
  try {
    window.localStorage.setItem(OCO_STORAGE_KEY, JSON.stringify(pairs));
  } catch {
    // local UX hint only; OCO creation still works without persistence
  }
}

export function OrdersPanel({
  desk,
  userId,
  debug = false,
}: {
  desk: DeskSnapshot;
  userId: number;
  debug?: boolean;
}) {
  const { symbol } = useMarketFeed();
  const [tab, setTab] = useState<Tab>("orders");
  const [amendEntry, setAmendEntry] = useState<DeskOrderEntry | null>(null);
  const state = desk.state;

  const orders = state?.orders.items ?? [];
  const stops = state?.stops.items ?? [];
  const positions = (desk.positions ?? []).filter((entry) => Number(entry.position.size) !== 0);
  const conditionals = desk.conditionals;
  const derivativeMeta = desk.isPerp
    ? findDerivativeMeta(
        [...orders, ...stops],
        desk.isDelivery ? "delivery" : "perpetual",
      )
    : null;
  const [tpSl, setTpSl] = useState<DeskPerpPosition | null>(null);
  const [ocoPairs, setOcoPairs] = useState<Record<string, string>>(readOcoPairs);
  const display = useMemo(() => displayForConfig(state?.symbol.config ?? null), [state?.symbol.config]);
  const panelRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (tpSl) panelRef.current?.scrollTo({ top: 0, left: 0 });
  }, [tpSl]);

  const ocoKey = (id: string) => `${symbol ?? ""}:${id}`;
  const rememberOcoPair = (left: string, right: string) => {
    setOcoPairs((current) => {
      const next = { ...current, [ocoKey(left)]: right, [ocoKey(right)]: left };
      writeOcoPairs(next);
      return next;
    });
  };
  const ocoPartner = (id: string): string | null => ocoPairs[ocoKey(id)] ?? null;
  const cancelConditional = async (entry: DeskConditionalOrder) => {
    const partnerId = ocoPartner(entry.id);
    const partnerEntry = partnerId
      ? conditionals.find((row) => row.id === partnerId) ?? null
      : null;
    const targets = [entry];
    if (partnerEntry?.state === "pending") targets.push(partnerEntry);
    // Mark and submit both OCO legs together; the pair mapping is only removed
    // by the effect below once both legs are terminal, so the OCO badge stays
    // visible while either leg is still pending/cancel-pending.
    const results = await Promise.allSettled(
      targets.map((target) => desk.cancelConditional(target)),
    );
    if (results[0].status === "rejected") throw results[0].reason;
  };
  const replaceConditional = async (
    entry: DeskConditionalOrder,
    updates: { triggerPrice: string; price: string; volume: string },
  ) => {
    if (!updates.triggerPrice || !updates.volume) {
      throw new Error("Trigger price and volume are required.");
    }
    if (updates.triggerPrice && display.priceTick && !isMultipleOfStep(updates.triggerPrice, display.priceTick)) {
      throw new Error(`Trigger price must be a multiple of the ${display.priceTick} tick.`);
    }
    const market = entry.order_type === "market";
    if (!market) {
      if (!updates.price) throw new Error("Limit price is required.");
      if (display.priceTick && !isMultipleOfStep(updates.price, display.priceTick)) {
        throw new Error(`Limit price must be a multiple of the ${display.priceTick} tick.`);
      }
    }
    await desk.cancelConditional(entry);
    await desk.placeConditional({
      side: entry.side === "buy" ? "Buy" : "Sell",
      leverage: entry.leverage,
      type: market ? "Market" : "Limit",
      tif: market ? "IOC" : "GTC",
      price: updates.price,
      volume: updates.volume,
      trigger_price: updates.triggerPrice,
      trigger_kind: entry.trigger_kind,
      reduce_only: entry.reduce_only,
      maker_fee_rate: "0",
      taker_fee_rate: "0",
      client_order_id: newClientId(),
    });
  };

  // OCO bracket: when one leg triggers, cancel the still-pending partner and
  // drop the pair once both are terminal. The persisted pair key is scoped by
  // target so another market's conditionals are never touched.
  const ocoRunning = useRef(new Set<string>());
  useEffect(() => {
    if (!symbol) return;
    const prefix = `${symbol}:`;
    const byId = new Map(conditionals.map((entry) => [entry.id, entry]));
    for (const [key, partnerId] of Object.entries(ocoPairs)) {
      if (!key.startsWith(prefix)) continue;
      const id = key.slice(prefix.length);
      const left = byId.get(id);
      const right = byId.get(partnerId);
      if (!left || !right) continue;
      const triggerPending =
        (left.state === "triggered" && right.state === "pending") ||
        (right.state === "triggered" && left.state === "pending");
      if (!triggerPending) continue;
      const target = left.state === "pending" ? left : right;
      const guard = `${prefix}${target.id}`;
      if (!ocoRunning.current.has(guard)) {
        ocoRunning.current.add(guard);
        void desk
          .cancelConditional(target)
          .catch(() => undefined)
          .finally(() => ocoRunning.current.delete(guard));
      }
    }
    const removals = ocoPairsToRemove(conditionals, ocoPairs, prefix);
    if (removals.length > 0) {
      setOcoPairs((current) => {
        const next = { ...current };
        for (const key of removals) delete next[key];
        writeOcoPairs(next);
        return next;
      });
    }
  }, [conditionals, ocoPairs, symbol, desk.cancelConditional]);

  const tabs: Array<{ id: Tab; label: string; count?: number }> = [
    {
      id: "orders",
      label: "Open orders",
      count: (state?.orders.total ?? orders.length) + desk.pendingOrders.length,
    },
    { id: "stops", label: "Parked stops", count: stops.length },
    ...(desk.isPerp
      ? [
          { id: "positions" as Tab, label: "Positions", count: positions.length },
          {
            id: "conditional" as Tab,
            label: "Conditional",
            count: conditionals.filter((entry) => entry.state !== "cancelled").length,
          },
        ]
      : []),
    { id: "history", label: "History" },
  ];

  return (
    <div className="panel orders-panel" ref={panelRef}>
      <div className="panel-head">
        <div className="tabs" role="tablist" aria-label="Orders and positions">
          {tabs.map((entry, index) => (
            <button
              key={entry.id}
              id={`orders-tab-${entry.id}`}
              type="button"
              role="tab"
              aria-selected={tab === entry.id}
              aria-controls="orders-tab-panel"
              tabIndex={tab === entry.id ? 0 : -1}
              className={tab === entry.id ? "active" : ""}
              onClick={() => setTab(entry.id)}
              onKeyDown={(event) =>
                moveTabFocus(event, index, tabs.length, (next) =>
                  setTab(tabs[next].id),
                )
              }
            >
              {entry.label}
              {entry.count !== undefined ? (
                <>
                  {" "}
                  <span className="count">{entry.count}</span>
                </>
              ) : null}
            </button>
          ))}
        </div>
      </div>

      <div
        className="orders-tab-panel"
        id="orders-tab-panel"
        role="tabpanel"
        aria-labelledby={`orders-tab-${tab}`}
      >
      {tab === "orders" ? (
        <OrdersTable
          entries={orders}
          pendingOrders={desk.pendingOrders}
          pendingCancels={desk.pendingCancelSequences}
          pendingAmends={desk.pendingAmendOrders}
          display={display}
          symbolConfig={state?.symbol.config ?? null}
          derivativeMeta={derivativeMeta}
          isDerivative={desk.isPerp}
          lastTradePrice={state?.book.last_trade_price ?? null}
          onCancel={desk.cancelOrder}
          onAmend={setAmendEntry}
          empty="No resting orders"
        />
      ) : null}
      {tab === "stops" ? (
        <OrdersTable
          entries={stops}
          pendingCancels={desk.pendingCancelSequences}
          pendingAmends={desk.pendingAmendOrders}
          display={display}
          symbolConfig={state?.symbol.config ?? null}
          derivativeMeta={derivativeMeta}
          isDerivative={desk.isPerp}
          lastTradePrice={state?.book.last_trade_price ?? null}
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
          ocoPartner={ocoPartner}
          onCancel={cancelConditional}
          onReplace={replaceConditional}
        />
      ) : null}
      {tab === "positions" ? (
        <>
          {tpSl ? (
            <TpSlEditor
              entry={tpSl}
              display={display}
              onClose={() => setTpSl(null)}
              onPlace={async (entry, triggerKind, triggerPrice, execution, price) => {
                const size = Number(entry.position.size);
                if (!Number.isFinite(size) || size === 0) {
                  throw new Error("the position is flat");
                }
                return desk.placeConditional({
                  side: size > 0 ? "Sell" : "Buy",
                  leverage: 1,
                  type: execution === "market" ? "Market" : "Limit",
                  tif: execution === "market" ? "IOC" : "GTC",
                  price,
                  volume: entry.position.size.replace(/^-/, ""),
                  trigger_price: triggerPrice,
                  trigger_kind: triggerKind,
                  reduce_only: true,
                  maker_fee_rate: "0",
                  taker_fee_rate: "0",
                  client_order_id: newClientId(),
                });
              }}
              onOco={rememberOcoPair}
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
      {tab === "history" ? (
        <DeskHistoryPanel
          product={desk.isPerp ? "perpetual" : "spot"}
          target={symbol ?? ""}
          userId={userId}
          symbolLabel={
            state?.symbol.config
              ? `${state.symbol.config.base_asset.code}/${state.symbol.config.quote_asset.code}`
              : symbol ?? ""
          }
          display={display}
          events={desk.events}
          cursor={desk.cursor}
          historyVersion={desk.historyVersion}
          paused={desk.paused}
          togglePause={desk.togglePause}
          resetEvents={desk.resetEvents}
          debug={debug}
        />
      ) : null}
      </div>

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
  pendingOrders = [],
  pendingCancels,
  pendingAmends,
  display,
  symbolConfig,
  derivativeMeta,
  isDerivative,
  lastTradePrice,
  onCancel,
  onAmend,
  empty,
  stops = false,
}: {
  entries: DeskOrderEntry[];
  pendingOrders?: PendingDeskOrder[];
  pendingCancels?: Set<number>;
  pendingAmends?: Record<number, PendingAmendOverlay>;
  display: SymbolDisplay;
  symbolConfig: SymbolConfig | null;
  derivativeMeta: DerivativeEconomicsMeta | null;
  isDerivative: boolean;
  lastTradePrice: string | null;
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
        {pendingOrders.map((entry) => (
          <tr key={entry.intentId} className="pending-order-row" title="Waiting for the dispatcher to bind this intent">
            <td className="mono muted">pending</td>
            <td className={entry.side === "Sell" ? "sell" : "buy"}>{entry.side}</td>
            <td className="num mono">
              {entry.type === "Market" ? "Market" : formatSymbolPrice(entry.price, display)}
            </td>
            <td className="num mono">{formatSymbolQuantity(entry.volume, display)}</td>
            <td className="num mono muted">—</td>
            <td className="actions-cell">
              <span className="badge warn">{entry.status.replaceAll("_", " ")}</span>
            </td>
          </tr>
        ))}
        {entries.length === 0 && pendingOrders.length === 0 ? (
          <tr>
            <td colSpan={6} className="empty">{empty}</td>
          </tr>
        ) : (
          entries.map((entry) => {
            const order = entry.order;
            const economics =
              entry.economics ??
              (isDerivative && derivativeMeta
                ? estimateDerivativeEconomics(order, symbolConfig, derivativeMeta, {
                    fallbackPrice: lastTradePrice,
                  })
                : null);
            const freeze =
              economics?.freeze ??
              estimateSpotFreeze(order, isDerivative ? null : symbolConfig, lastTradePrice);
            const perpetual = economics?.perpetual;
            const delivery = economics?.delivery;
            const freezeTitle = freeze
              ? [
                  ...(perpetual
                    ? [
                        `${perpetual.leverage}x ${perpetual.position}`,
                        `notional ${formatAmount(perpetual.notional)} ${perpetual.fee.asset}`,
                        Number(perpetual.initial_margin) > 0
                          ? `IM ${formatAmount(perpetual.initial_margin)} ${perpetual.fee.asset}`
                          : "reduce-only fee reserve",
                        `fee ${formatAmount(perpetual.fee.amount)} ${perpetual.fee.asset}`,
                      ]
                    : []),
                  ...(delivery
                    ? [
                        ...(delivery.leverage !== undefined
                          ? [`${delivery.leverage}x ${delivery.position ?? ""}`.trim()]
                          : []),
                        `notional ${formatAmount(delivery.notional_base)} ${delivery.fee.asset}`,
                        Number(delivery.initial_margin) > 0
                          ? `IM ${formatAmount(delivery.initial_margin)} ${delivery.fee.asset}`
                          : "reduce-only fee reserve",
                        `fee ${formatAmount(delivery.fee.amount)} ${delivery.fee.asset}`,
                      ]
                    : []),
                  `${freeze.role} ${freeze.basis.replaceAll("_", " ")} · ref ${formatSymbolPrice(freeze.reference_price, display)}`,
                ].join(" · ")
              : undefined;
            const amendable = order.live === "Limit";
            const canceling = pendingCancels?.has(order.sequence) ?? false;
            const pendingAmend = pendingAmends?.[order.sequence];
            const displayedPrice = pendingAmend?.price || order.price;
            const displayedVolume = pendingAmend?.volume || order.volume;
            return (
              <tr key={`${order.side}-${order.sequence}`} title={typeLabel(order)}>
                <td className="mono">{order.sequence}</td>
                <td className={order.side === "Sell" ? "sell" : "buy"}>{order.side}</td>
                <td className="num mono">{formatSymbolPrice(stops ? order.stop_price : displayedPrice, display)}</td>
                <td className="num mono">{formatSymbolQuantity(displayedVolume, display)}</td>
                <td className="num mono" title={freezeTitle}>
                  {freeze ? `${formatAmount(freeze.amount)} ${freeze.asset}` : "—"}
                </td>
                <td className="actions-cell">
                  {canceling ? (
                    <span className="badge warn" title="Cancel submitted; waiting for the terminal state">Cancel pending</span>
                  ) : pendingAmend ? (
                    <span className="badge warn" title="Amend submitted; waiting for the new sequence/terms">Amend pending</span>
                  ) : (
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
                  )}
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
  onOco,
}: {
  entry: DeskPerpPosition;
  display: SymbolDisplay;
  onClose: () => void;
  onPlace: (
    entry: DeskPerpPosition,
    triggerKind: "take_profit" | "stop_loss",
    triggerPrice: string,
    execution: "limit" | "market",
    price: string,
  ) => Promise<DeskConditionalResult>;
  onOco?: (first: string, second: string) => void;
}) {
  const [takeProfit, setTakeProfit] = useState("");
  const [stopLoss, setStopLoss] = useState("");
  const [execution, setExecution] = useState<"limit" | "market">("limit");
  const [limitPrice, setLimitPrice] = useState("");
  const [triggerRef, setTriggerRef] = useState<"mark" | "last">("mark");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const size = Number(entry.position.size);
  const markText = entry.mark?.mark ?? "";
  const mark = Number(markText);
  const applyHelper = (kind: TpSlTriggerKind, basis: "move" | "roe", value: number) => {
    const price = tpSlPrice(entry, kind, basis, value, display.priceTick);
    if (!price) return;
    if (kind === "take_profit") setTakeProfit(price);
    else setStopLoss(price);
  };
  const preparePrice = (triggerValue: string): string => {
    const trigger = triggerValue.trim();
    if (!/^\d+(?:\.\d+)?$/.test(trigger) || !(Number(trigger) > 0)) {
      throw new Error("Enter a positive trigger price.");
    }
    if (display.priceTick && !isMultipleOfStep(trigger, display.priceTick)) {
      throw new Error(`Trigger price must be a multiple of the ${display.priceTick} tick.`);
    }
    if (execution === "market") {
      if (!(mark > 0)) {
        throw new Error("A live mark is required to size a market-at-trigger order.");
      }
      return markText;
    }
    const price = (limitPrice.trim() || trigger).trim();
    if (!/^\d+(?:\.\d+)?$/.test(price) || !(Number(price) > 0)) {
      throw new Error("Enter a positive limit price.");
    }
    if (display.priceTick && !isMultipleOfStep(price, display.priceTick)) {
      throw new Error(`Limit price must be a multiple of the ${display.priceTick} tick.`);
    }
    const band = perpPriceBandError(price, mark > 0 ? markText : null, 500, display.priceTick);
    if (band) throw new Error(band);
    return price;
  };
  const submit = async () => {
    const triggers: { kind: TpSlTriggerKind; trigger: string }[] = [];
    if (takeProfit.trim()) triggers.push({ kind: "take_profit", trigger: takeProfit.trim() });
    if (stopLoss.trim()) triggers.push({ kind: "stop_loss", trigger: stopLoss.trim() });
    if (triggers.length === 0) {
      setError("Enter a take-profit or stop-loss trigger");
      return;
    }
    let orders: { kind: TpSlTriggerKind; trigger: string; price: string }[];
    try {
      orders = triggers.map((order) => ({
        ...order,
        price: preparePrice(order.trigger),
      }));
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const placed: string[] = [];
      for (const order of orders) {
        const response = await onPlace(entry, order.kind, order.trigger, execution, order.price);
        placed.push(response.order_id);
      }
      if (placed.length === 2) onOco?.(placed[0], placed[1]);
      onClose();
    } catch (failure) {
      setError(humanizeDeskError(failure));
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
      <label className="line-field compact-field">
        <span className="line-label">Trigger reference</span>
        <select
          value={triggerRef}
          onChange={(event) => setTriggerRef(event.target.value as "mark" | "last")}
        >
          <option value="mark">Mark price</option>
          <option value="last" disabled title="Last-price triggers are not supported by this ledger version">
            Last price (unsupported)
          </option>
        </select>
        <span className="line-unit" />
      </label>
      <div className="tp-sl-fields">
        <label className="line-field compact-field">
          <span className="line-label">Execution at trigger</span>
          <select
            value={execution}
            onChange={(event) => setExecution(event.target.value as "limit" | "market")}
          >
            <option value="limit">Limit</option>
            <option value="market">Market</option>
          </select>
          <span className="line-unit" />
        </label>
        {execution === "limit" ? (
          <label className="line-field compact-field">
            <span className="line-label">Limit price (blank = trigger)</span>
            <input
              value={limitPrice}
              inputMode="decimal"
              placeholder={takeProfit.trim() || stopLoss.trim() || "trigger price"}
              onChange={(event) => setLimitPrice(event.target.value)}
            />
            <span className="line-unit" />
          </label>
        ) : null}
        <div className="muted small">
          Trigger reference: replicated mark only. Last-price stops are not yet supported by the ledger conditional path.
        </div>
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
        <div className="tp-sl-helpers">
          <span className="muted small">TP:</span>
          {[1, 2, 5].map((pct) => (
            <button key={`tp-move-${pct}`} type="button" className="ghost" onClick={() => applyHelper("take_profit", "move", pct)}>
              +{pct}%
            </button>
          ))}
          {[10, 25].map((pct) => (
            <button key={`tp-roe-${pct}`} type="button" className="ghost" onClick={() => applyHelper("take_profit", "roe", pct)}>
              ROE {pct}%
            </button>
          ))}
          <span className="muted small">SL:</span>
          {[1, 2, 5].map((pct) => (
            <button key={`sl-move-${pct}`} type="button" className="ghost" onClick={() => applyHelper("stop_loss", "move", pct)}>
              -{pct}%
            </button>
          ))}
          {[10, 25].map((pct) => (
            <button key={`sl-roe-${pct}`} type="button" className="ghost" onClick={() => applyHelper("stop_loss", "roe", pct)}>
              ROE {pct}%
            </button>
          ))}
        </div>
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
  ocoPartner,
  onCancel,
  onReplace,
}: {
  conditionals: DeskConditionalOrder[];
  display: SymbolDisplay;
  ocoPartner: (id: string) => string | null;
  onCancel: (entry: DeskConditionalOrder) => Promise<unknown>;
  onReplace: (
    entry: DeskConditionalOrder,
    updates: { triggerPrice: string; price: string; volume: string },
  ) => Promise<unknown>;
}) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showCancelled, setShowCancelled] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editTrigger, setEditTrigger] = useState("");
  const [editPrice, setEditPrice] = useState("");
  const [editVolume, setEditVolume] = useState("");
  const visible = showCancelled
    ? conditionals
    : conditionals.filter((entry) => entry.state !== "cancelled");
  const editing = conditionals.find((entry) => entry.id === editingId) ?? null;
  return (
    <>
      <div className="conditionals-tools">
        <label className="check small">
          <input
            type="checkbox"
            checked={showCancelled}
            onChange={(event) => setShowCancelled(event.target.checked)}
          />
          Show cancelled
        </label>
        <span className="muted small">{visible.length} shown</span>
      </div>
      {error ? <div className="result-banner bad">{error}</div> : null}
      <table className="data-table conditionals-table">
        <thead>
          <tr>
            <th>Trigger</th>
            <th>Side</th>
            <th>Type</th>
            <th className="num">Size</th>
            <th className="num">Limit / ref</th>
            <th className="num">Trigger price</th>
            <th>Reduce-only</th>
            <th>State</th>
            <th className="actions-cell" />
          </tr>
        </thead>
        <tbody>
          {visible.length === 0 ? (
            <tr>
              <td colSpan={9} className="empty">No conditional orders</td>
            </tr>
          ) : (
            visible.map((entry) => {
              const partnerId = ocoPartner(entry.id);
              const partner = partnerId
                ? conditionals.find((row) => row.id === partnerId) ?? null
                : null;
              return (
                <tr key={entry.id}>
                  <td className={entry.trigger_kind === "take_profit" ? "buy" : "sell"}>
                    {entry.trigger_kind === "take_profit" ? "Take profit" : "Stop loss"}
                    {partner ? <span className="badge neutral oco-badge">OCO</span> : null}
                  </td>
                  <td className={entry.side === "buy" ? "buy" : "sell"}>
                    {entry.side === "buy" ? "Buy" : "Sell"}
                  </td>
                  <td>{entry.order_type === "market" ? "Market" : "Limit"}</td>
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
                        entry.state === "pending" || entry.state === "cancel_pending"
                          ? "warn"
                          : entry.state === "triggered"
                            ? "good"
                            : "neutral"
                      }`}
                    >
                      {entry.state.replaceAll("_", " ")}
                    </span>
                  </td>
                  <td className="actions-cell">
                    {entry.state === "pending" ? (
                      <div className="actions">
                        <button
                          type="button"
                          className="ghost"
                          disabled={busy === entry.id}
                          onClick={() => {
                            setEditingId(entry.id);
                            setEditTrigger(entry.trigger_price);
                            setEditPrice(entry.price);
                            setEditVolume(entry.volume);
                          }}
                        >
                          Edit
                        </button>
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
                              setError(humanizeDeskError(failure));
                            } finally {
                              setBusy(null);
                            }
                          }}
                        >
                          {busy === entry.id
                            ? "…"
                            : partner?.state === "pending"
                              ? "Cancel OCO"
                              : "Cancel"}
                        </button>
                      </div>
                    ) : null}
                  </td>
                </tr>
              );
            })
          )}
        </tbody>
      </table>
      {editing ? (
        <form
          className="conditional-edit-form"
          onSubmit={async (event) => {
            event.preventDefault();
            setBusy(editing.id);
            setError(null);
            try {
              await onReplace(editing, {
                triggerPrice: editTrigger.trim(),
                price: editPrice.trim(),
                volume: editVolume.trim(),
              });
              setEditingId(null);
            } catch (failure) {
              setError(humanizeDeskError(failure));
            } finally {
              setBusy(null);
            }
          }}
        >
          <span className="muted small">
            Edit conditional (cancel + re-place · {editing.order_type === "market" ? "market" : "limit"}):
          </span>
          <input aria-label="Trigger price" value={editTrigger} onChange={(e) => setEditTrigger(e.target.value)} placeholder="Trigger price" inputMode="decimal" />
          <input
            aria-label={editing.order_type === "market" ? "Reference price" : "Limit price"}
            value={editPrice}
            onChange={(e) => setEditPrice(e.target.value)}
            placeholder={editing.order_type === "market" ? "Reference price" : "Limit price"}
            inputMode="decimal"
          />
          <input aria-label="Volume" value={editVolume} onChange={(e) => setEditVolume(e.target.value)} placeholder="Volume" inputMode="decimal" />
          <button type="submit" className="primary" disabled={busy === editing.id}>Save</button>
          <button type="button" className="ghost" onClick={() => setEditingId(null)}>Close</button>
        </form>
      ) : null}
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
      <input aria-label="New price" placeholder={`New price (${entry.order.price})`} value={price} inputMode="decimal" onChange={(event) => setPrice(event.target.value)} />
      <input aria-label="New volume" placeholder={`New volume (${entry.order.volume})`} value={volume} inputMode="decimal" onChange={(event) => setVolume(event.target.value)} />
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
