// Bottom panel for the options page: positions, open orders, order history,
// exercise records and collateral transfers. Pending 202 intents stay in Open
// Orders with their replicated state until the dispatcher binds them.

import { useMemo, useState } from "react";
import type {
  OptionChainRow,
  OptionOrderView,
  OptionPositionView,
  OptionSettlementRecord,
  OptionTransfer,
} from "../../lib/options";
import type { DeskTarget } from "../../lib/types";
import {
  fixed,
  fixedExact,
  orderStateLabel,
  timestamp,
  usd,
} from "../../lib/optionFormat";

export interface OptionsPositionRow {
  target: DeskTarget;
  view: OptionPositionView;
  symbol: string;
  mark: string | null;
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
  chain: OptionChainRow[];
  /** Resolve a ledger contract id when the visible chain omits the strike. */
  symbolFor?: (contract: number) => string;
  settlements: OptionsSettlementRow[];
  transfers: OptionsTransferRow[];
  onSelectPosition: (row: OptionsPositionRow) => void;
  onClosePosition: (row: OptionsPositionRow) => void;
  onAddMargin?: (row: OptionsPositionRow) => void;
  onCancel: (order: OptionOrderView) => Promise<void>;
}

type Tab = "positions" | "open" | "history" | "exercise" | "transactions";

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
  chain,
  symbolFor,
  settlements,
  transfers,
  onSelectPosition,
  onClosePosition,
  onAddMargin,
  onCancel,
}: Props) {
  const [tab, setTab] = useState<Tab>("positions");
  const [cancelling, setCancelling] = useState<string | null>(null);
  const openOrders = useMemo(() => orders.filter(isOpen), [orders]);
  const activePositions = useMemo(
    () => positions.filter((row) => Number(row.view.position.size) !== 0),
    [positions],
  );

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
        <div className="tabs" role="tablist">
          <TabButton tab="positions" active={tab} onClick={setTab}>
            Positions <span className="count">{activePositions.length}</span>
          </TabButton>
          <TabButton tab="open" active={tab} onClick={setTab}>
            Open orders <span className="count">{openOrders.length}</span>
          </TabButton>
          <TabButton tab="history" active={tab} onClick={setTab}>
            Order history <span className="count">{orders.length}</span>
          </TabButton>
          <TabButton tab="exercise" active={tab} onClick={setTab}>
            Exercise history <span className="count">{settlements.length}</span>
          </TabButton>
          <TabButton tab="transactions" active={tab} onClick={setTab}>
            Transactions <span className="count">{transfers.length}</span>
          </TabButton>
        </div>
        <span className="muted small">
          {openOrders.length > 0 ? `${openOrders.length} working` : "no working orders"}
        </span>
      </div>

      <div className="options-bottom-body">
        {tab === "positions" ? (
          <PositionsTable
            rows={activePositions}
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
            cancel={cancel}
            cancelling={cancelling}
            empty="No working option orders"
          />
        ) : null}
        {tab === "history" ? (
          <OrdersTable
            orders={orders}
            chain={chain}
            symbolFor={symbolFor}
            empty="No option orders yet"
          />
        ) : null}
        {tab === "exercise" ? <SettlementsTable rows={settlements} /> : null}
        {tab === "transactions" ? <TransfersTable rows={transfers} /> : null}
      </div>
    </section>
  );
}

function TabButton({
  tab,
  active,
  onClick,
  children,
}: {
  tab: Tab;
  active: Tab;
  onClick: (tab: Tab) => void;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      className={active === tab ? "active" : ""}
      onClick={() => onClick(tab)}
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
  onSelect,
  onClose,
  onAddMargin,
}: {
  rows: OptionsPositionRow[];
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
            return (
              <tr
                key={`${row.target.id}:${row.view.position.contract}`}
                onClick={() => onSelect(row)}
                className="clickable-row"
              >
                <td className="mono">{row.symbol}</td>
                <td className={size >= 0 ? "buy" : "sell"}>
                  {size >= 0 ? "LONG" : "SHORT"}
                </td>
                <td className="num mono">{fixedExact(row.view.position.size)}</td>
                <td className="num mono">{fixed(row.view.position.entry_price, 4)}</td>
                <td className="num mono">{row.mark ? fixed(row.mark, 4) : "—"}</td>
                <td className={`num mono ${pnl === null ? "" : pnl >= 0 ? "buy" : "sell"}`}>
                  {pnl === null ? "—" : `${pnl >= 0 ? "+" : ""}${usd(pnl)}`}
                </td>
                <td className="num mono">{fixed(row.view.position.margin, 2)}</td>
                <td className="num mono">{leverage === null ? "—" : `${leverage.toFixed(2)}x`}</td>
                <td className="num mono">{fixed(row.view.position.realized_pnl, 2)}</td>
                <td className="actions-cell options-row-actions">
                  {onAddMargin ? (
                    <button
                      type="button"
                      className="ghost options-row-action options-row-add"
                      onClick={(event) => {
                        event.stopPropagation();
                        onAddMargin(row);
                      }}
                    >
                      Add margin
                    </button>
                  ) : null}
                  <button
                    type="button"
                    className="ghost options-row-action options-row-close"
                    onClick={(event) => {
                      event.stopPropagation();
                      onClose(row);
                    }}
                  >
                    Close
                  </button>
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
  cancel,
  cancelling,
  empty,
}: {
  orders: OptionOrderView[];
  chain: OptionChainRow[];
  symbolFor?: (contract: number) => string;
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
                  title={`ledger contract ${order.contract}`}
                >
                  {contractSymbol(chain, order.contract, symbolFor)}
                </td>
                <td className={order.side === "Buy" ? "buy" : "sell"}>{order.side}</td>
                <td className="num mono">{fixed(order.price, 4)}</td>
                <td className="num mono">{fixedExact(order.volume)}</td>
                <td className="num mono">{fixedExact(order.filled_volume)}</td>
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

function SettlementsTable({ rows }: { rows: OptionsSettlementRow[] }) {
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
              <td className="num mono">{fixed(row.record.settlement_price, 4)}</td>
              <td className="num mono">{fixedExact(row.record.contracts)}</td>
              <td className="num mono">{usd(row.record.value)}</td>
              <td className="num mono">{usd(row.record.fee)}</td>
              <td className="num mono">{usd(row.record.shortfall)}</td>
              <td className={row.record.long ? "buy" : "sell"}>{row.record.long ? "LONG" : "SHORT"}</td>
              <td className="num mono">{row.record.seq}</td>
            </tr>
          ))
        )}
      </tbody>
    </table>
  );
}

function TransfersTable({ rows }: { rows: OptionsTransferRow[] }) {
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
              <td>{row.transfer.direction}</td>
              <td className="num mono">{usd(row.transfer.amount)}</td>
              <td>
                <span className={`badge ${row.transfer.state === "complete" ? "good" : row.transfer.state === "failed" ? "bad" : "warn"}`}>
                  {row.transfer.state}
                </span>
              </td>
              <td className="muted small">{row.transfer.reason || "—"}</td>
              <td className="num mono">{timestamp(row.transfer.updated_ms)}</td>
            </tr>
          ))
        )}
      </tbody>
    </table>
  );
}
