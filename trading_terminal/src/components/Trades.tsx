import { useEffect, useState } from "react";
import type { TapeEntry } from "../hooks/useMarketFeed";
import {
  parseStoredChoice,
  readStorage,
  TERMINAL_TRADES_MIN_QTY_KEY,
  TERMINAL_TRADES_SIDE_KEY,
  writeStorage,
} from "../lib/persistence";
import {
  formatSymbolPrice,
  formatSymbolQuantity,
  type SymbolDisplay,
} from "../lib/symbolFormat";

export function Trades({
  trades,
  display,
}: {
  trades: TapeEntry[];
  display: SymbolDisplay;
}) {
  const [sideFilter, setSideFilter] = useState<"all" | "BUY" | "SELL">(() =>
    parseStoredChoice(readStorage(TERMINAL_TRADES_SIDE_KEY), ["all", "BUY", "SELL"] as const, "all"),
  );
  const [minQty, setMinQty] = useState(() => readStorage(TERMINAL_TRADES_MIN_QTY_KEY) ?? "");
  useEffect(() => {
    writeStorage(TERMINAL_TRADES_SIDE_KEY, sideFilter);
  }, [sideFilter]);
  useEffect(() => {
    writeStorage(TERMINAL_TRADES_MIN_QTY_KEY, minQty);
  }, [minQty]);
  const minimum = Number(minQty);
  const filtered = trades.filter((trade) => {
    if (sideFilter !== "all" && trade.side !== sideFilter) return false;
    if (minQty.trim() !== "" && Number.isFinite(minimum) && Number(trade.qty) < minimum) {
      return false;
    }
    return true;
  });
  return (
    <div className="panel trades-panel">
      <div className="panel-head">
        <h2>Trades</h2>
        <div className="tape-filters">
          <select
            value={sideFilter}
            onChange={(event) =>
              setSideFilter(event.target.value as "all" | "BUY" | "SELL")
            }
            aria-label="Filter trades by side"
          >
            <option value="all">All sides</option>
            <option value="BUY">Buy</option>
            <option value="SELL">Sell</option>
          </select>
          <input
            value={minQty}
            onChange={(event) => setMinQty(event.target.value)}
            placeholder="Min qty"
            inputMode="decimal"
            aria-label="Minimum trade quantity"
          />
          <span className="muted">
            {filtered.length}/{trades.length}
          </span>
        </div>
      </div>
      <table className="tape-table">
        <thead>
          <tr>
            <th>Time (UTC)</th>
            <th>Side</th>
            <th className="num">Price</th>
            <th className="num">Qty</th>
          </tr>
        </thead>
        <tbody>
          {filtered.length === 0 ? (
            <tr>
              <td colSpan={4} className="empty">
                {trades.length === 0 ? "no trades yet" : "no trades match this filter"}
              </td>
            </tr>
          ) : (
            filtered.map((trade) => (
              <tr key={trade.id}>
                <td className="muted" title={trade.title}>{trade.time}</td>
                <td className={trade.side === "BUY" ? "buy" : "sell"}>{trade.side}</td>
                <td className="num">{formatSymbolPrice(trade.price, display)}</td>
                <td className="num">{formatSymbolQuantity(trade.qty, display)}</td>
              </tr>
            ))
          )}
        </tbody>
      </table>
    </div>
  );
}
