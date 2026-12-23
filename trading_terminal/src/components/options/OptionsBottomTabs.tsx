// Bottom panel for the options page: positions, open orders, order history,
// exercise records and collateral transfers. Pending 202 intents stay in Open
// Orders with their replicated state until the dispatcher binds them.

import { useMemo, useState } from "react";
import { moveTabFocus } from "../../lib/a11y";
import type {
  OptionChainRow,
  OptionOrderView,
  OptionPositionView,
  OptionSettlementRecord,
  OptionTransfer,
} from "../../lib/options";
import type {
  OptionLifecycleStatus,
  OptionStatusTone,
} from "../../lib/historicalOptions";
import type { DeskTarget } from "../../lib/types";
import { leverageLabel, orderStateLabel, timestamp } from "../../lib/optionFormat";
import { csvCell, downloadCsv } from "../../lib/deskHistory";
import { humanizeDeskError } from "../../lib/deskErrors";
import { legStateLabel, transferStateTone } from "../../lib/transfers";
import {
  formatSymbolPrice,
  formatSymbolQuantity,
  formatSymbolQuote,
  type SymbolDisplay,
} from "../../lib/symbolFormat";

export interface OptionsPositionRow {
  target: DeskTarget;
  view: OptionPositionView;
  symbol: string;
  mark: string | null;
  /** Ledger lifecycle state (ExpiryHalt/Settling/Settled/Expired/...). */
  status: OptionLifecycleStatus;
  statusLabel: string;
  statusTone: OptionStatusTone;
  settlementNote: string | null;
  closeBlockedReason: string | null;
  marginBlockedReason: string | null;
}

export interface OptionsSettlementRow {
  target: DeskTarget;
  record: OptionSettlementRecord;
  symbol: string;
}

export interface OptionsTransferRow {
  target: DeskTarget;
  transfer: OptionTransfer;
}

interface Props {
  positions: OptionsPositionRow[];
  orders: OptionOrderView[];
  /** Bounded rows for the history tab; open orders/ticket use `orders`. */
  historyOrders?: OptionOrderView[];
  chain: OptionChainRow[];
  /** Resolve a ledger contract id when the visible chain omits the strike. */
  symbolFor?: (contract: number) => string;
  /** Contract price/quantity precision for prices, sizes and quote values. */
  display: SymbolDisplay;
  settlements: OptionsSettlementRow[];
  transfers: OptionsTransferRow[];
  onSelectPosition: (row: OptionsPositionRow) => void;
  onClosePosition: (row: OptionsPositionRow) => void;
  onAddMargin?: (row: OptionsPositionRow) => void;
  onCancel: (order: OptionOrderView) => Promise<void>;
  /** Lazy REST history behind the bounded recent-order snapshot. */
  onHistory?: () => void | Promise<void>;
  historyStatus?: "idle" | "loading" | "loaded" | "error";
  historyTabCount?: string;
  historyStatusText?: string;
  historyHasMore?: boolean;
  historyLoadingMore?: boolean;
  onHistoryLoadMore?: () => void | Promise<void>;
  onHistoryRetry?: () => void | Promise<void>;
}

type Tab = "positions" | "open" | "history" | "exercise" | "transactions";

const TABS: readonly Tab[] = [
  "positions",
  "open",
  "history",
  "exercise",
  "transactions",
];

const TERMINAL_STATES = new Set([
  "Filled",
  "Cancelled",
  "Rejected",
  "Expired",
  "Unknown",
  "filled",
  "cancelled",
  "rejected",
  "expired",
  "unknown",
]);

function isOpen(order: OptionOrderView): boolean {
  return !TERMINAL_STATES.has(order.order.state);
}

function contractSymbol(
  chain: OptionChainRow[],
  contract: number,
  symbolFor?: (contract: number) => string,
): string {
  return (
    chain.find((row) => row.contract === contract)?.symbol ??
    symbolFor?.(contract) ??
    `contract ${contract}`
  );
}

function positionPnl(row: OptionsPositionRow): number | null {
  const size = Number(row.view.position.size);
  const entry = Number(row.view.position.entry_price);
  const mark = Number(row.mark ?? row.view.mark?.mark ?? 0);
  const multiplier = Number(
    (row.view.contract?.contract_multiplier as string | undefined) ?? 100,
  );
  if (![size, entry, mark, multiplier].every(Number.isFinite) || mark <= 0) return null;
  return (mark - entry) * multiplier * size;
}

export function OptionsBottomTabs({
  positions,
  orders,
  historyOrders,
  chain,
  symbolFor,
  display,
  settlements,
  transfers,
  onSelectPosition,
  onClosePosition,
  onAddMargin,
  onCancel,
  onHistory,
  historyStatus = "idle",
  historyTabCount,
  historyStatusText,
  historyHasMore = false,
  historyLoadingMore = false,
  onHistoryLoadMore,
  onHistoryRetry,
}: Props) {
  const [tab, setTab] = useState<Tab>("positions");
  const [cancelling, setCancelling] = useState<string | null>(null);
  const selectTab = (next: Tab) => {
    setTab(next);
    if (next === "history") void onHistory?.();
  };
  const onTabKeyDown = (event: React.KeyboardEvent<HTMLButtonElement>, tab: Tab) =>
    moveTabFocus(event, TABS.indexOf(tab), TABS.length, (next) =>
      selectTab(TABS[next]),
    );
  const visibleHistoryOrders = historyOrders ?? orders;
  const openOrders = useMemo(() => orders.filter(isOpen), [orders]);
  const activePositions = useMemo(
    () => positions.filter((row) => Number(row.view.position.size) !== 0),
    [positions],
  );
  const exportCurrent = () => {
    let rows: string[][];
    if (tab === "positions") {
      rows = [
        ["contract", "side", "size", "entry", "mark", "margin", "realizedPnl"],
        ...activePositions.map((row) => [
          row.symbol,
          Number(row.view.position.size) >= 0 ? "LONG" : "SHORT",
          row.view.position.size,
          row.view.position.entry_price,
          row.mark ?? "",
          row.view.position.margin,
          row.view.position.realized_pnl,
        ]),
      ];
    } else if (tab === "open" || tab === "history") {
      const source = tab === "open" ? openOrders : visibleHistoryOrders;
      rows = [
        ["contract", "side", "price", "volume", "filled", "state", "orderId", "createdSeq"],
        ...source.map((entry) => [
          contractSymbol(chain, entry.order.contract, symbolFor),
          entry.order.side,
          entry.order.price,
          entry.order.volume,
          entry.order.filled_volume,
          entry.order.state,
          String(entry.order.id),
          String(entry.order.created_seq),
        ]),
      ];
    } else if (tab === "exercise") {
      rows = [
        ["contract", "contracts", "settlementPrice", "intrinsic", "value", "fee", "shortfall", "long", "seq"],
        ...settlements.map((row) => [
          row.symbol,
          row.record.contracts,
          row.record.settlement_price,
          row.record.intrinsic,
          row.record.value,
          row.record.fee,
          row.record.shortfall,
          String(row.record.long),
          String(row.record.seq),
        ]),
      ];
    } else {
      rows = [
        ["transferId", "direction", "amount", "asset", "state", "reason", "updatedMs"],
        ...transfers.map((row) => [
          row.transfer.transfer_id,
          row.transfer.direction,
          row.transfer.amount,
          "USD",
          legStateLabel(row.transfer.state),
          row.transfer.reason,
          String(row.transfer.updated_ms),
        ]),
      ];
    }
    downloadCsv(`options-${tab}.csv`, rows.map((row) => row.map(csvCell).join(",")).join("\n"));
  };

  const cancel = async (order: OptionOrderView) => {
    setCancelling(order.order.id);
    try {
      await onCancel(order);
    } catch {
      // The next poll restores the authoritative order state; the BFF error
      // is surfaced by the page warning when it has one.
    } finally {
      setCancelling(null);
    }
  };

  return (
    <section className="panel options-bottom">
      <div className="panel-head options-bottom-head">
        <div className="tabs" role="tablist" aria-label="Options positions and history">
          <TabButton tab="positions" active={tab} onClick={selectTab} onKeyDown={onTabKeyDown}>
            Positions <span className="count">{activePositions.length}</span>
          </TabButton>
          <TabButton tab="open" active={tab} onClick={selectTab} onKeyDown={onTabKeyDown}>
            Open orders <span className="count">{openOrders.length}</span>
          </TabButton>
          <TabButton tab="history" active={tab} onClick={selectTab} onKeyDown={onTabKeyDown}>
            Order history{" "}
            <span
              className={`count ${historyStatus === "loading" ? "loading" : ""}`}
              title={
                historyStatus === "loaded"
                  ? historyHasMore
                    ? "Loaded order history; more orders remain on the server"
                    : "Loaded order history from the server"
                  : "Recent orders from the live snapshot; open History to load server pages"
              }
            >
              {historyTabCount ?? visibleHistoryOrders.length}
            </span>
          </TabButton>
          <TabButton tab="exercise" active={tab} onClick={selectTab} onKeyDown={onTabKeyDown}>
            Exercise history <span className="count">{settlements.length}</span>
          </TabButton>
          <TabButton tab="transactions" active={tab} onClick={selectTab} onKeyDown={onTabKeyDown}>
            Transactions <span className="count">{transfers.length}</span>
          </TabButton>
        </div>
        <div className="options-bottom-actions">
          <span className="muted small">
            {openOrders.length > 0 ? `${openOrders.length} working` : "no working orders"}
          </span>
          <button type="button" className="ghost options-export" onClick={exportCurrent}>
            Export CSV
          </button>
        </div>
      </div>

      <div
        className="options-bottom-body"
        id="options-bottom-panel"
        role="tabpanel"
        aria-labelledby={`options-tab-${tab}`}
      >
        {tab === "positions" ? (
          <PositionsTable
            rows={activePositions}
            display={display}
            onSelect={onSelectPosition}
            onClose={onClosePosition}
            onAddMargin={onAddMargin}
          />
        ) : null}
        {tab === "open" ? (
          <OrdersTable
            orders={openOrders}
            chain={chain}
            symbolFor={symbolFor}
            display={display}
            cancel={cancel}
            cancelling={cancelling}
            empty="No working option orders"
          />
        ) : null}
        {tab === "history" ? (
          <>
            <div
              className={`options-history-status ${historyStatus}`}
              role="status"
              data-options-history={historyStatus}
            >
              <span>
                {historyStatusText ??
                  `Recent ${visibleHistoryOrders.length} orders in the live snapshot.`}
              </span>
              {historyStatus === "error" && onHistoryRetry ? (
                <button
                  type="button"
                  className="chip-button"
                  onClick={() => void onHistoryRetry()}
                >
                  Retry
                </button>
              ) : null}
            </div>
            <OrdersTable
              orders={visibleHistoryOrders}
              chain={chain}
              symbolFor={symbolFor}
              display={display}
              empty="No option orders yet"
            />
            {historyStatus === "loaded" &&
            (historyHasMore || historyLoadingMore) &&
            onHistoryLoadMore ? (
              <div className="history-more">
                <button
                  type="button"
                  className="ghost"
                  disabled={historyLoadingMore}
                  onClick={() => void onHistoryLoadMore()}
                >
                  {historyLoadingMore ? "Loading…" : "Load more"}
                </button>
              </div>
            ) : null}
          </>
        ) : null}
        {tab === "exercise" ? <SettlementsTable rows={settlements} display={display} /> : null}
        {tab === "transactions" ? <TransfersTable rows={transfers} display={display} /> : null}
      </div>
    </section>
  );
}

function TabButton({
  tab,
  active,
  onClick,
  onKeyDown,
  children,
}: {
  tab: Tab;
  active: Tab;
  onClick: (tab: Tab) => void;
  onKeyDown: (event: React.KeyboardEvent<HTMLButtonElement>, tab: Tab) => void;
  children: React.ReactNode;
}) {
  return (
    <button
      id={`options-tab-${tab}`}
      type="button"
      role="tab"
      aria-selected={active === tab}
      aria-controls="options-bottom-panel"
      tabIndex={active === tab ? 0 : -1}
      className={active === tab ? "active" : ""}
      onClick={() => onClick(tab)}
      onKeyDown={(event) => onKeyDown(event, tab)}
    >
      {children}
    </button>
  );
}

function positionLeverage(row: OptionsPositionRow): number | null {
  const size = Math.abs(Number(row.view.position.size));
  const mark = Number(row.mark ?? row.view.mark?.mark ?? 0);
  const margin = Number(row.view.position.margin);
  const multiplier = Number(
    (row.view.contract?.contract_multiplier as string | undefined) ?? 100,
  );
  if (![size, mark, margin, multiplier].every(Number.isFinite)) return null;
  if (size <= 0 || mark <= 0 || margin <= 0) return null;
  return (mark * multiplier * size) / margin;
}

function PositionsTable({
  rows,
  display,
  onSelect,
  onClose,
  onAddMargin,
}: {
  rows: OptionsPositionRow[];
  display: SymbolDisplay;
  onSelect: (row: OptionsPositionRow) => void;
  onClose: (row: OptionsPositionRow) => void;
  onAddMargin?: (row: OptionsPositionRow) => void;
}) {
  return (
    <table className="data-table options-table">
      <thead>
        <tr>
          <th>Contract</th>
          <th>Side</th>
          <th className="num">Size</th>
          <th className="num">Entry</th>
          <th className="num">Mark</th>
          <th className="num">uPnL</th>
          <th className="num">Margin</th>
          <th className="num">Leverage</th>
          <th className="num">Realized</th>
          <th className="actions-cell" />
        </tr>
      </thead>
      <tbody>
        {rows.length === 0 ? (
          <tr>
            <td colSpan={10} className="empty">No open option positions</td>
          </tr>
        ) : (
          rows.map((row) => {
            const size = Number(row.view.position.size);
            const pnl = positionPnl(row);
            const leverage = positionLeverage(row);
            const actionsBlocked = Boolean(row.closeBlockedReason && row.marginBlockedReason);
            return (
              <tr
                key={`${row.target.id}:${row.view.position.contract}`}
                onClick={() => onSelect(row)}
                onKeyDown={(event) => {
                  if (event.target !== event.currentTarget) return;
                  if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    onSelect(row);
                  }
                }}
                tabIndex={0}
                className="clickable-row"
              >
                <td className="mono option-contract-cell">
                  <span className="option-contract-symbol">{row.symbol}</span>
                  {row.status !== "trading" ? (
                    <span className={`badge ${row.statusTone}`} data-option-status={row.status}>
                      {row.statusLabel}
                    </span>
                  ) : null}
                  {row.settlementNote ? (
                    <span className="muted small option-settlement-note">{row.settlementNote}</span>
                  ) : null}
                </td>
                <td className={size >= 0 ? "buy" : "sell"}>
                  {size >= 0 ? "LONG" : "SHORT"}
                </td>
                <td className="num mono">{formatSymbolQuantity(row.view.position.size.replace(/^-/, ""), display)}</td>
                <td className="num mono">{formatSymbolPrice(row.view.position.entry_price, display)}</td>
                <td className="num mono">{row.mark ? formatSymbolPrice(row.mark, display) : "—"}</td>
                <td className={`num mono ${pnl === null ? "" : pnl >= 0 ? "buy" : "sell"}`}>
                  {pnl === null
                    ? "—"
                    : `${pnl >= 0 ? "+" : ""}${formatSymbolQuote(String(pnl), display)}`}
                </td>
                <td className="num mono">{formatSymbolQuote(row.view.position.margin, display)}</td>
                <td className="num mono">{leverage === null ? "—" : leverageLabel(leverage)}</td>
                <td className="num mono">{formatSymbolQuote(row.view.position.realized_pnl, display)}</td>
                <td className="actions-cell options-row-actions">
                  {actionsBlocked ? (
                    <span
                      className="muted small option-row-unavailable"
                      title={row.closeBlockedReason ?? row.marginBlockedReason ?? undefined}
                    >
                      {row.settlementNote ?? row.statusLabel}
                    </span>
                  ) : (
                    <>
                      {onAddMargin ? (
                        <button
                          type="button"
                          className="ghost options-row-action options-row-add"
                          disabled={Boolean(row.marginBlockedReason)}
                          title={row.marginBlockedReason ?? "Add margin"}
                          onClick={(event) => {
                            event.stopPropagation();
                            if (row.marginBlockedReason) return;
                            onAddMargin(row);
                          }}
                        >
                          Add margin
                        </button>
                      ) : null}
                      <button
                        type="button"
                        className="ghost options-row-action options-row-close"
                        disabled={Boolean(row.closeBlockedReason)}
                        title={row.closeBlockedReason ?? "Close position reduce-only"}
                        onClick={(event) => {
                          event.stopPropagation();
                          if (row.closeBlockedReason) return;
                          onClose(row);
                        }}
                      >
                        Close
                      </button>
                    </>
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

function OrdersTable({
  orders,
  chain,
  symbolFor,
  display,
  cancel,
  cancelling,
  empty,
}: {
  orders: OptionOrderView[];
  chain: OptionChainRow[];
  symbolFor?: (contract: number) => string;
  display: SymbolDisplay;
  cancel?: (order: OptionOrderView) => Promise<void>;
  cancelling?: string | null;
  empty: string;
}) {
  return (
    <table className="data-table options-table">
      <thead>
        <tr>
          <th>Contract</th>
          <th>Side</th>
          <th className="num">Price</th>
          <th className="num">Volume</th>
          <th className="num">Filled</th>
          <th>State</th>
          <th className="num">Seq</th>
          {cancel ? <th className="actions-cell" /> : null}
        </tr>
      </thead>
      <tbody>
        {orders.length === 0 ? (
          <tr>
            <td colSpan={cancel ? 8 : 7} className="empty">{empty}</td>
          </tr>
        ) : (
          orders.map((entry) => {
            const order = entry.order;
            return (
              <tr key={order.id}>
                <td
                  className="mono"
                  title={`contract ${order.contract}`}
                >
                  {contractSymbol(chain, order.contract, symbolFor)}
                </td>
                <td className={order.side === "Buy" ? "buy" : "sell"}>{order.side}</td>
                <td className="num mono">{formatSymbolPrice(order.price, display)}</td>
                <td className="num mono">{formatSymbolQuantity(order.volume, display)}</td>
                <td className="num mono">{formatSymbolQuantity(order.filled_volume, display)}</td>
                <td>
                  <span className={`badge ${isOpen(entry) ? "warn" : "neutral"}`}>
                    {orderStateLabel(order.state)}
                  </span>
                  {order.cancel_pending ? <span className="badge warn">cancel pending</span> : null}
                </td>
                <td className="num mono">{order.engine_sequence ?? "—"}</td>
                {cancel ? (
                  <td className="actions-cell">
                    <button
                      type="button"
                      disabled={cancelling === order.id || order.cancel_pending}
                      onClick={() => void cancel(entry)}
                    >
                      {cancelling === order.id ? "Cancelling…" : "Cancel"}
                    </button>
                  </td>
                ) : null}
              </tr>
            );
          })
        )}
      </tbody>
    </table>
  );
}

function SettlementsTable({ rows, display }: { rows: OptionsSettlementRow[]; display: SymbolDisplay }) {
  return (
    <table className="data-table options-table">
      <thead>
        <tr>
          <th>Contract</th>
          <th className="num">Settlement</th>
          <th className="num">Contracts</th>
          <th className="num">Value</th>
          <th className="num">Fee</th>
          <th className="num">Shortfall</th>
          <th>Side</th>
          <th className="num">Seq</th>
        </tr>
      </thead>
      <tbody>
        {rows.length === 0 ? (
          <tr>
            <td colSpan={8} className="empty">No expiry settlements</td>
          </tr>
        ) : (
          rows.map((row) => (
            <tr key={`${row.target.id}:${row.record.contract}`}>
              <td className="mono">{row.symbol}</td>
              <td className="num mono">{formatSymbolPrice(row.record.settlement_price, display)}</td>
              <td className="num mono">{formatSymbolQuantity(row.record.contracts, display)}</td>
              <td className="num mono">{formatSymbolQuote(row.record.value, display)}</td>
              <td className="num mono">{formatSymbolQuote(row.record.fee, display)}</td>
              <td className="num mono">{formatSymbolQuote(row.record.shortfall, display)}</td>
              <td className={row.record.long ? "buy" : "sell"}>{row.record.long ? "LONG" : "SHORT"}</td>
              <td className="num mono">{row.record.seq}</td>
            </tr>
          ))
        )}
      </tbody>
    </table>
  );
}

function TransfersTable({ rows, display }: { rows: OptionsTransferRow[]; display: SymbolDisplay }) {
  return (
    <table className="data-table options-table">
      <thead>
        <tr>
          <th>Transfer</th>
          <th>Direction</th>
          <th className="num">Amount</th>
          <th>State</th>
          <th>Reason</th>
          <th className="num">Updated</th>
        </tr>
      </thead>
      <tbody>
        {rows.length === 0 ? (
          <tr>
            <td colSpan={6} className="empty">No collateral transfers</td>
          </tr>
        ) : (
          rows.map((row) => (
            <tr key={`${row.target.id}:${row.transfer.transfer_id}`}>
              <td className="mono muted">{row.transfer.transfer_id.slice(-10)}</td>
              <td>{row.transfer.direction === "deposit" ? "Spot → Options" : "Options → Spot"}</td>
              <td className="num mono">{formatSymbolQuote(row.transfer.amount, display)}</td>
              <td>
                <span
                  className={`badge ${transferStateTone(row.transfer.state)}`}
                  title={row.transfer.state}
                >
                  {legStateLabel(row.transfer.state)}
                </span>
              </td>
              <td className="muted small" title={row.transfer.reason}>
                {row.transfer.reason ? humanizeDeskError(row.transfer.reason) : "—"}
              </td>
              <td className="num mono">{timestamp(row.transfer.updated_ms)}</td>
            </tr>
          ))
        )}
      </tbody>
    </table>
  );
}
