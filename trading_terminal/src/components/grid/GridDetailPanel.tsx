// Per-strategy detail: working/terminal child orders, fills, PnL and transfer
// history. Reads the scoped grid detail endpoints and refreshes on grid/WS
// updates; all values are exact decimal strings emitted by the BFF.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { BotStatusPill } from "../bots/BotWidgets";
import { formatAmount } from "../../lib/format";
import { createSingleFlight, type SingleFlight } from "../../lib/refresh";
import { formatLocalDateTime } from "../../lib/time";
import {
  buildGridRiskUpdateBody,
  getGridDetail,
  getGridFills,
  getGridOrders,
  getGridPnl,
  gridDrainStatus,
  gridRiskDraftFrom,
  gridRiskDraftMatches,
  gridRiskReference,
  formatGridPriceText,
  getGridTransfers,
  gridOrderIsTerminal,
  gridOrderStateLabel,
  pnlTone,
  shortGridId,
  updateGridRisk,
  validateGridRiskDraft,
  type GridAlert,
  type GridDetail,
  type GridFillPage,
  type GridOrderPage,
  type GridPnl,
  type GridRiskFormValues,
  type GridRules,
  type GridTransferPage,
  type GridView,
} from "../../lib/grid";

interface Props {
  grid: GridView;
  target: string;
  userId: number;
  priceDecimals: number;
  baseAsset: string;
  quoteAsset: string;
  rules: GridRules | null;
  refreshNonce: number;
  alerts: GridAlert[];
  onClose: () => void;
  onGridUpdated: (grid: GridView) => void;
}

type DetailTab = "orders" | "fills" | "pnl" | "transfers" | "ladder";
type OrderFilter = "working" | "all" | "terminal";

interface GridDetailRequest {
  token: number;
  target: string;
  userId: number;
  strategyId: number;
  tab: DetailTab;
  orderFilter: OrderFilter;
}

function messageOf(error: unknown): string {
  if (error instanceof Error && error.message) return error.message;
  return "request failed";
}

function pnlClass(value: string): string {
  return pnlTone(value);
}

function SideLabel({ side }: { side: string | null }) {
  const label = side ? side.toUpperCase() : "—";
  return <span className={`grid-detail-side ${side ?? ""}`}>{label}</span>;
}

export function GridDetailPanel({
  grid,
  target,
  userId,
  priceDecimals,
  baseAsset,
  quoteAsset,
  rules,
  refreshNonce,
  alerts,
  onClose,
  onGridUpdated,
}: Props) {
  const strategyId = grid.strategy_id;
  const [tab, setTab] = useState<DetailTab>("orders");
  const [orderFilter, setOrderFilter] = useState<OrderFilter>("working");
  const [detail, setDetail] = useState<GridDetail | null>(null);
  const [orders, setOrders] = useState<GridOrderPage | null>(null);
  const [fills, setFills] = useState<GridFillPage | null>(null);
  const [pnl, setPnl] = useState<GridPnl | null>(null);
  const [transfers, setTransfers] = useState<GridTransferPage | null>(null);
  const [loading, setLoading] = useState(false);
  const [moreBusy, setMoreBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [riskDraft, setRiskDraft] = useState<GridRiskFormValues>(() =>
    gridRiskDraftFrom(grid),
  );
  const [riskErrors, setRiskErrors] = useState<
    Partial<Record<"takeProfitPrice" | "stopLossPrice" | "rangeAction", string>>
  >({});
  const [riskBusy, setRiskBusy] = useState(false);
  const [riskMessage, setRiskMessage] = useState<string | null>(null);
  const latestRequest = useRef(0);
  const requestContext = useRef({ target, userId, strategyId, tab, orderFilter });
  requestContext.current = { target, userId, strategyId, tab, orderFilter };
  const loaderRef = useRef<SingleFlight<GridDetailRequest> | null>(null);
  const riskDirtyRef = useRef(false);

  const drain = gridDrainStatus(grid);
  const riskReference = gridRiskReference(grid);
  const riskMode =
    grid.mode === "short" ? "short" : grid.mode === "neutral" ? "neutral" : "long";
  const riskValidation = useMemo(
    () =>
      rules
        ? validateGridRiskDraft(riskDraft, rules, riskReference, riskMode)
        : { ok: false, errors: {} },
    [riskDraft, riskReference, riskMode, rules],
  );
  const riskUnchanged = gridRiskDraftMatches(riskDraft, grid);
  const riskEditable =
    (grid.status === "active" || grid.status === "armed") && rules !== null;
  if (!loaderRef.current) {
    loaderRef.current = createSingleFlight<GridDetailRequest>(async (request) => {
      const current = () => request.token === latestRequest.current;
      try {
        // Only the visible tab is read. Switching tabs (or a change to the
        // selected strategy's ledger sequence) starts at most one coalesced
        // request instead of refetching every endpoint on each stream wave.
        if (request.tab === "orders") {
          const page = await getGridOrders(request.target, request.userId, request.strategyId, {
            state: request.orderFilter === "all" ? null : request.orderFilter,
            limit: 200,
          });
          if (current()) setOrders(page);
        } else if (request.tab === "fills") {
          const page = await getGridFills(request.target, request.userId, request.strategyId, {
            limit: 100,
          });
          if (current()) setFills(page);
        } else if (request.tab === "pnl") {
          const next = await getGridPnl(request.target, request.userId, request.strategyId);
          if (current()) setPnl(next);
        } else if (request.tab === "transfers") {
          const page = await getGridTransfers(request.target, request.userId, request.strategyId, {
            limit: 100,
          });
          if (current()) setTransfers(page);
        } else {
          const next = await getGridDetail(request.target, request.userId, request.strategyId);
          if (current()) setDetail(next);
        }
      } catch (caught) {
        if (current()) setError(messageOf(caught));
      } finally {
        if (current()) setLoading(false);
      }
    });
  }

  const load = useCallback(() => {
    const request: GridDetailRequest = {
      ...requestContext.current,
      token: ++latestRequest.current,
    };
    setLoading(true);
    setError(null);
    void loaderRef.current?.run(request);
  }, []);

  const setRiskField = (field: keyof GridRiskFormValues, value: string) => {
    riskDirtyRef.current = true;
    setRiskDraft((current) => ({ ...current, [field]: value }) as GridRiskFormValues);
    setRiskErrors((current) => ({ ...current, [field]: undefined }));
    setRiskMessage(null);
  };

  const resetRisk = () => {
    riskDirtyRef.current = false;
    setRiskDraft(gridRiskDraftFrom(grid));
    setRiskErrors({});
    setRiskMessage(null);
  };

  const saveRisk = async () => {
    if (!rules || riskBusy || riskUnchanged || !riskValidation.ok) return;
    setRiskBusy(true);
    setRiskMessage(null);
    setRiskErrors({});
    try {
      const updated = await updateGridRisk(
        strategyId,
        buildGridRiskUpdateBody(target, userId, grid, riskDraft),
      );
      riskDirtyRef.current = false;
      setRiskDraft(gridRiskDraftFrom(updated));
      setRiskMessage("Risk controls saved.");
      onGridUpdated(updated);
    } catch (caught) {
      setRiskMessage(messageOf(caught));
    } finally {
      setRiskBusy(false);
    }
  };

  // Drop the previous strategy's rows as soon as the selection changes.
  useEffect(() => {
    setDetail(null);
    setOrders(null);
    setFills(null);
    setPnl(null);
    setTransfers(null);
    setMoreBusy(false);
  }, [strategyId, target, userId]);

  useEffect(() => {
    load();
  }, [tab, orderFilter, strategyId, target, userId, grid.updated_seq, grid.revision, refreshNonce, load]);

  // Follow stream/PATCH updates while the editor is untouched, but never
  // overwrite a draft the user has already changed.
  useEffect(() => {
    if (riskDirtyRef.current) return;
    setRiskDraft(gridRiskDraftFrom(grid));
    setRiskErrors({});
  }, [grid.take_profit_price, grid.stop_loss_price, grid.range_action]);

  const loadMoreOrders = async () => {
    if (!orders?.has_more || orders.next_before_seq === null || moreBusy || loading) return;
    const token = latestRequest.current;
    setMoreBusy(true);
    setError(null);
    try {
      const page = await getGridOrders(target, userId, strategyId, {
        state: orderFilter === "all" ? null : orderFilter,
        beforeSeq: orders.next_before_seq,
        beforeOrderId: orders.next_before_order_id,
        limit: 200,
      });
      if (token !== latestRequest.current) return;
      setOrders((current) => {
        if (!current) return page;
        const seen = new Set(current.orders.map((row) => row.order_id));
        return {
          ...page,
          orders: [...current.orders, ...page.orders.filter((row) => !seen.has(row.order_id))],
        };
      });
    } catch (caught) {
      setError(messageOf(caught));
    } finally {
      setMoreBusy(false);
    }
  };

  const loadMoreFills = async () => {
    if (!fills?.has_more || fills.next_before_trade_id === null || moreBusy || loading) return;
    const token = latestRequest.current;
    setMoreBusy(true);
    setError(null);
    try {
      const page = await getGridFills(target, userId, strategyId, {
        beforeTradeId: fills.next_before_trade_id,
        limit: 100,
      });
      if (token !== latestRequest.current) return;
      setFills((current) => {
        if (!current) return page;
        const seen = new Set(current.fills.map((row) => `${row.trade_id}:${row.order_id}`));
        return {
          ...page,
          fills: [
            ...current.fills,
            ...page.fills.filter((row) => !seen.has(`${row.trade_id}:${row.order_id}`)),
          ],
        };
      });
    } catch (caught) {
      setError(messageOf(caught));
    } finally {
      setMoreBusy(false);
    }
  };

  const loadMoreTransfers = async () => {
    if (!transfers?.has_more || transfers.next_before_seq === null || moreBusy || loading) return;
    const token = latestRequest.current;
    setMoreBusy(true);
    setError(null);
    try {
      const page = await getGridTransfers(target, userId, strategyId, {
        beforeSeq: transfers.next_before_seq,
        limit: 100,
      });
      if (token !== latestRequest.current) return;
      setTransfers((current) => {
        if (!current) return page;
        const seen = new Set(current.transfers.map((row) => `${row.seq}:${row.transfer_id}`));
        return {
          ...page,
          transfers: [
            ...current.transfers,
            ...page.transfers.filter((row) => !seen.has(`${row.seq}:${row.transfer_id}`)),
          ],
        };
      });
    } catch (caught) {
      setError(messageOf(caught));
    } finally {
      setMoreBusy(false);
    }
  };

  const actions = (
    <div className="grid-detail-actions">
      <button type="button" className="grid-ghost-btn" disabled={loading} onClick={load}>
        {loading ? "Refreshing…" : "Refresh"}
      </button>
      <button type="button" className="grid-ghost-btn" onClick={onClose}>
        Close
      </button>
    </div>
  );

  const levelRows = useMemo(
    () => detail?.levels ?? [],
    [detail?.levels],
  );

  return (
    <section className="grid-panel grid-detail" aria-label={`Grid ${strategyId} detail`}>
      <header className="grid-detail-head">
        <div>
          <span className="grid-panel-kicker">Strategy detail</span>
          <h3>
            {grid.symbol} · Grid #{grid.strategy_id}
          </h3>
          <p>
            {grid.spacing} · rev {grid.revision} ·{" "}
            {grid.reference_price
              ? `ref ${formatGridPriceText(grid.reference_price, priceDecimals)}`
              : grid.start_trigger_price
                ? `trigger ${grid.start_trigger_direction ?? "above"} ${formatGridPriceText(
                    grid.start_trigger_price,
                    priceDecimals,
                  )}`
                : "awaiting trigger"}{" "}
            · created{" "}
            {formatLocalDateTime(grid.created_ts_ms)}
          </p>
        </div>
        <div className="grid-detail-head-right">
          <BotStatusPill status={grid.status} />
          {actions}
        </div>
      </header>

      {drain ? (
        <div
          className={`grid-drain-status ${drain.active ? "active" : "done"}`}
          role="status"
        >
          <strong>{drain.label}</strong>
          <span>{drain.detail}</span>
        </div>
      ) : null}
      {alerts.length > 0 ? (
        <ul className="grid-alerts" aria-label="Grid alerts">
          {alerts.map((alert) => (
            <li key={alert.alertId} className={`grid-alert ${alert.severity}`}>
              <strong>{alert.kind.replaceAll("_", " ")}</strong>
              <span>{alert.message}</span>
            </li>
          ))}
        </ul>
      ) : null}

      {grid.pending_action ? (
        <div className="grid-detail-alert" role="status">
          <strong>Pending {grid.pending_action.kind}</strong>
          <span>
            {grid.pending_action.reason}
            {grid.pending_action.level !== null
              ? ` · level ${grid.pending_action.level}`
              : ""}
            {grid.pending_action.side ? ` · ${grid.pending_action.side}` : ""}
            {` · qty ${formatAmount(grid.pending_action.qty)} · price ${formatGridPriceText(
              grid.pending_action.price,
              priceDecimals,
            )}`}
          </span>
        </div>
      ) : null}

      <details className="grid-risk-editor" open>
        <summary>
          <span>TP/SL &amp; range controls</span>
          <span className="grid-risk-current">
            {grid.take_profit_price
              ? `TP ${formatGridPriceText(grid.take_profit_price, priceDecimals)}`
              : "No TP"}{" "}
            ·{" "}
            {grid.stop_loss_price
              ? `SL ${formatGridPriceText(grid.stop_loss_price, priceDecimals)}`
              : "No SL"}{" "}
            · {grid.range_action ?? "no range exit"}
          </span>
        </summary>
        {riskEditable ? (
          <form
            className="grid-risk-form"
            onSubmit={(event) => {
              event.preventDefault();
              void saveRisk();
            }}
          >
            <label htmlFor={`grid-tp-${strategyId}`}>
              Take profit
              <input
                id={`grid-tp-${strategyId}`}
                value={riskDraft.takeProfitPrice}
                onChange={(event) => setRiskField("takeProfitPrice", event.target.value)}
                inputMode="decimal"
                placeholder="Optional exact price"
                aria-invalid={Boolean(riskErrors.takeProfitPrice)}
              />
            </label>
            {riskErrors.takeProfitPrice ? (
              <small className="grid-risk-error" role="alert">
                {riskErrors.takeProfitPrice}
              </small>
            ) : null}
            <label htmlFor={`grid-sl-${strategyId}`}>
              Stop loss
              <input
                id={`grid-sl-${strategyId}`}
                value={riskDraft.stopLossPrice}
                onChange={(event) => setRiskField("stopLossPrice", event.target.value)}
                inputMode="decimal"
                placeholder="Optional exact price"
                aria-invalid={Boolean(riskErrors.stopLossPrice)}
              />
            </label>
            {riskErrors.stopLossPrice ? (
              <small className="grid-risk-error" role="alert">
                {riskErrors.stopLossPrice}
              </small>
            ) : null}
            <label htmlFor={`grid-range-${strategyId}`}>
              Range exit
              <select
                id={`grid-range-${strategyId}`}
                value={riskDraft.rangeAction}
                onChange={(event) => setRiskField("rangeAction", event.target.value)}
              >
                <option value="">Disabled</option>
                <option value="pause">Pause</option>
                <option value="close">Close</option>
              </select>
            </label>
            {riskErrors.rangeAction ? (
              <small className="grid-risk-error" role="alert">
                {riskErrors.rangeAction}
              </small>
            ) : null}
            <div className="grid-risk-actions">
              <button
                type="submit"
                className="grid-action-btn primary"
                disabled={riskBusy || riskUnchanged || !riskValidation.ok || !rules}
              >
                {riskBusy ? "Saving…" : "Save risk controls"}
              </button>
              <button
                type="button"
                className="grid-ghost-btn"
                disabled={riskBusy || riskUnchanged}
                onClick={resetRisk}
              >
                Reset
              </button>
            </div>
            {riskMessage ? (
              <p
                className={`grid-risk-message ${riskMessage === "Risk controls saved." ? "good" : "bad"}`}
                role="status"
              >
                {riskMessage}
              </p>
            ) : null}
          </form>
        ) : (
          <p className="grid-risk-readonly">
            Risk controls are editable while the strategy is active or armed.
          </p>
        )}
      </details>

      <div className="grid-detail-summary">
        <div>
          <span>Inventory</span>
          <strong>
            {formatAmount(grid.filled_qty)} <small>{baseAsset}</small>
          </strong>
        </div>
        <div>
          <span>Cancelled qty</span>
          <strong>
            {formatAmount(grid.cancelled_qty)} <small>{baseAsset}</small>
          </strong>
        </div>
        <div>
          <span>Working children</span>
          <strong>{grid.working_children}</strong>
        </div>
        <div>
          <span>Dormant levels</span>
          <strong>{grid.dormant_levels.length}</strong>
        </div>
        <div>
          <span>Config fingerprint</span>
          <strong className="mono" title={grid.config_fingerprint}>
            {shortGridId(grid.config_fingerprint, 6)}
          </strong>
        </div>
      </div>

      {error ? (
        <div className="grid-detail-error" role="alert">
          {error}
        </div>
      ) : null}

      <div className="grid-detail-tabs" role="tablist" aria-label="Grid strategy detail tabs">
        {(
          [
            ["orders", `Orders${orders ? ` (${orders.orders.length}${orders.has_more ? "+" : ""})` : ""}`],
            ["fills", `Fills${fills ? ` (${fills.fills.length}${fills.has_more ? "+" : ""})` : ""}`],
            ["pnl", "PnL"],
            ["transfers", `Transfers${transfers ? ` (${transfers.transfers.length}${transfers.has_more ? "+" : ""})` : ""}`],
            ["ladder", "Ladder"],
          ] as const
        ).map(([value, label]) => (
          <button
            key={value}
            type="button"
            role="tab"
            aria-selected={tab === value}
            className={tab === value ? "active" : ""}
            onClick={() => setTab(value)}
          >
            {label}
          </button>
        ))}
      </div>

      {tab === "orders" ? (
        <div className="grid-detail-body">
          <div className="grid-detail-subtabs" role="group" aria-label="Order filter">
            {(["working", "all", "terminal"] as const).map((value) => (
              <button
                key={value}
                type="button"
                className={orderFilter === value ? "active" : ""}
                onClick={() => setOrderFilter(value)}
              >
                {value === "working" ? "Working" : value === "all" ? "All" : "Terminal"}
              </button>
            ))}
          </div>
          {orders && orders.orders.length > 0 ? (
            <div className="grid-detail-table-wrap">
              <table className="grid-detail-table">
                <thead>
                  <tr>
                    <th>Level</th>
                    <th>Side</th>
                    <th className="num">Price</th>
                    <th className="num">Qty</th>
                    <th className="num">Filled</th>
                    <th>State</th>
                    <th>Engine seq</th>
                    <th>Order</th>
                  </tr>
                </thead>
                <tbody>
                  {orders.orders.map((order) => (
                    <tr key={order.order_id}>
                      <td>{order.level}</td>
                      <td>
                        <SideLabel side={order.side} />
                      </td>
                      <td className="num">{formatGridPriceText(order.price, priceDecimals)}</td>
                      <td className="num">{formatAmount(order.volume)}</td>
                      <td className="num">{formatAmount(order.filled_volume)}</td>
                      <td>
                        <span className={`grid-detail-state ${gridOrderIsTerminal(order.state) ? "terminal" : "working"}`}>
                          {gridOrderStateLabel(order.state)}
                          {order.cancel_pending ? " · cancel pending" : ""}
                        </span>
                      </td>
                      <td className="mono">{order.engine_sequence ?? "—"}</td>
                      <td className="mono" title={order.order_id}>
                        {shortGridId(order.order_id)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
              {orders.has_more ? (
                <button type="button" className="grid-ghost-btn" disabled={moreBusy || loading} onClick={() => void loadMoreOrders()}>
                  {moreBusy ? "Loading…" : "Load more orders"}
                </button>
              ) : null}
            </div>
          ) : (
            <p className="grid-detail-empty">
              {orders ? "No managed child orders in this view." : loading ? "Loading orders…" : "No order data."}
            </p>
          )}
        </div>
      ) : null}

      {tab === "fills" ? (
        <div className="grid-detail-body">
          {fills && !fills.available ? (
            <p className="grid-detail-empty">
              Fill history projection is not configured on this BFF; working orders and PnL remain available from the ledger.
            </p>
          ) : fills && fills.fills.length > 0 ? (
            <div className="grid-detail-table-wrap">
              <table className="grid-detail-table">
                <thead>
                  <tr>
                    <th>Time</th>
                    <th>Level</th>
                    <th>Side</th>
                    <th className="num">Price</th>
                    <th className="num">Qty</th>
                    <th className="num">Notional</th>
                    <th className="num">Fee</th>
                    <th className="num">Realized PnL</th>
                  </tr>
                </thead>
                <tbody>
                  {fills.fills.map((fill) => (
                    <tr key={`${fill.trade_id}:${fill.order_id}`}>
                      <td>{formatLocalDateTime(fill.time_ms)}</td>
                      <td>{fill.level}</td>
                      <td>
                        <SideLabel side={fill.side} />
                        <span className="grid-detail-maker">{fill.maker ? "maker" : "taker"}</span>
                      </td>
                      <td className="num">{formatGridPriceText(fill.price, priceDecimals)}</td>
                      <td className="num">{formatAmount(fill.volume)}</td>
                      <td className="num">{formatAmount(fill.notional)}</td>
                      <td className="num">
                        {formatAmount(fill.fee)} <small>{fill.fee_asset}</small>
                      </td>
                      <td className={`num ${pnlClass(fill.realized_pnl)}`}>
                        {formatAmount(fill.realized_pnl)} <small>{quoteAsset}</small>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
              {fills.has_more ? (
                <button type="button" className="grid-ghost-btn" disabled={moreBusy || loading} onClick={() => void loadMoreFills()}>
                  {moreBusy ? "Loading…" : "Load more fills"}
                </button>
              ) : null}
            </div>
          ) : (
            <p className="grid-detail-empty">
              {fills ? "No fills recorded for this strategy yet." : loading ? "Loading fills…" : "No fill data."}
            </p>
          )}
        </div>
      ) : null}

      {tab === "pnl" ? (
        <div className="grid-detail-body">
          {pnl ? (
            <>
              <div className="grid-pnl-cards">
                <div>
                  <span>Total PnL</span>
                  <strong className={pnlClass(pnl.total_pnl)}>
                    {formatAmount(pnl.total_pnl)} <small>{quoteAsset}</small>
                  </strong>
                </div>
                <div>
                  <span>Realized</span>
                  <strong className={pnlClass(pnl.realized_pnl)}>
                    {formatAmount(pnl.realized_pnl)} <small>{quoteAsset}</small>
                  </strong>
                </div>
                <div>
                  <span>Unrealized</span>
                  <strong className={pnlClass(pnl.unrealized_pnl)}>
                    {formatAmount(pnl.unrealized_pnl)} <small>{quoteAsset}</small>
                  </strong>
                </div>
                <div>
                  <span>Fees paid (quote est.)</span>
                  <strong>{formatAmount(pnl.fees_paid)} <small>{quoteAsset}</small></strong>
                </div>
                <div>
                  <span>Gross PnL</span>
                  <strong className={pnlClass(pnl.gross_pnl)}>
                    {formatAmount(pnl.gross_pnl)} <small>{quoteAsset}</small>
                  </strong>
                </div>
                <div>
                  <span>Funding</span>
                  <strong>{formatAmount(pnl.funding_pnl)} <small>{quoteAsset}</small></strong>
                </div>
              </div>
              <div className="grid-pnl-meta">
                <div>
                  <span>Mark price</span>
                  <strong>{pnl.mark_price ? formatGridPriceText(pnl.mark_price, priceDecimals) : "—"}</strong>
                </div>
                <div>
                  <span>Average entry</span>
                  <strong>{pnl.average_entry_price ? formatGridPriceText(pnl.average_entry_price, priceDecimals) : "—"}</strong>
                </div>
                <div>
                  <span>Inventory</span>
                  <strong>
                    {formatAmount(pnl.inventory_qty)} {baseAsset}
                  </strong>
                </div>
                <div>
                  <span>Matched cycles</span>
                  <strong>{pnl.matched_cycles}</strong>
                </div>
                <div>
                  <span>Fills</span>
                  <strong>{pnl.fill_count}</strong>
                </div>
                <div>
                  <span>Transfers</span>
                  <strong>{pnl.transfer_count}</strong>
                </div>
              </div>
              <p className="grid-detail-note">
                PnL uses the activating reference for initial inventory cost basis, replay of projected fills
                including fees, and the current book mid or supplied mark for unrealized inventory. Transfers are
                separate from trading PnL.
              </p>
              <div className="grid-detail-actions">
                <button
                  type="button"
                  className="grid-ghost-btn"
                  disabled={loading}
                  onClick={load}
                >
                  Refresh PnL
                </button>
              </div>
            </>
          ) : (
            <p className="grid-detail-empty">{loading ? "Loading PnL…" : "No PnL data."}</p>
          )}
        </div>
      ) : null}

      {tab === "transfers" ? (
        <div className="grid-detail-body">
          {transfers && transfers.transfers.length > 0 ? (
            <div className="grid-detail-table-wrap">
              <table className="grid-detail-table">
                <thead>
                  <tr>
                    <th>Ledger seq</th>
                    <th>Direction</th>
                    <th>Asset</th>
                    <th className="num">Amount</th>
                    <th>Transfer id</th>
                  </tr>
                </thead>
                <tbody>
                  {transfers.transfers.map((transfer) => (
                    <tr key={`${transfer.seq}:${transfer.transfer_id}`}>
                      <td className="mono">{transfer.seq}</td>
                      <td>
                        <span className={`grid-detail-side ${transfer.direction === "add" ? "buy" : "sell"}`}>
                          {transfer.direction === "add" ? "ADD" : "TAKE"}
                        </span>
                      </td>
                      <td>{transfer.asset}</td>
                      <td className="num">{formatAmount(transfer.amount)}</td>
                      <td className="mono" title={transfer.transfer_id}>
                        {shortGridId(transfer.transfer_id, 8)}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
              {transfers.has_more ? (
                <button type="button" className="grid-ghost-btn" disabled={moreBusy || loading} onClick={() => void loadMoreTransfers()}>
                  {moreBusy ? "Loading…" : "Load more transfers"}
                </button>
              ) : null}
            </div>
          ) : (
            <p className="grid-detail-empty">
              {transfers
                ? "No live add/take transfers recorded for this strategy yet."
                : loading
                  ? "Loading transfers…"
                  : "No transfer data."}
            </p>
          )}
        </div>
      ) : null}

      {tab === "ladder" ? (
        <div className="grid-detail-body">
          {levelRows.length > 0 ? (
            <div className="grid-detail-table-wrap">
              <table className="grid-detail-table">
                <thead>
                  <tr>
                    <th>Level</th>
                    <th>Side</th>
                    <th className="num">Price</th>
                    <th>State</th>
                    <th className="num">Working</th>
                    <th className="num">Orders</th>
                    <th>Last order</th>
                  </tr>
                </thead>
                <tbody>
                  {levelRows.map((level) => (
                    <tr key={level.index} className={level.dormant ? "dormant" : ""}>
                      <td>{level.index}</td>
                      <td>
                        <SideLabel side={level.side} />
                      </td>
                      <td className="num">{formatGridPriceText(level.price, priceDecimals)}</td>
                      <td>
                        <span className={`grid-detail-state ${level.state}`}>{level.state}</span>
                      </td>
                      <td className="num">{level.working_children}</td>
                      <td className="num">{level.order_count}</td>
                      <td className="mono" title={level.last_order_id ?? ""}>
                        {level.last_order_id ? shortGridId(level.last_order_id) : "—"}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : (
            <p className="grid-detail-empty">
              {detail ? "Ladder levels are available after trigger activation." : loading ? "Loading ladder…" : "No ladder data."}
            </p>
          )}
        </div>
      ) : null}
    </section>
  );
}
