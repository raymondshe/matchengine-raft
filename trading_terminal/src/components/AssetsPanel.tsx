// Binance-style wallet strip above the ticket. The ledger is the authority,
// so a target without `ledgerAddr` shows "ledger off" instead of the desk's
// demo freeze estimate. `free` is available, `locked` is held for orders.

import type { DeskSnapshot } from "../hooks/useDesk";
import { addAmounts, formatAmount } from "../lib/format";

interface Props {
  desk: DeskSnapshot;
  userId: number;
}

export function AssetsPanel({ desk, userId }: Props) {
  const assets = desk.assets;
  const balances = assets?.balances ?? [];
  const ledger = assets?.ledger === true;

  return (
    <div className="panel assets-panel">
      <div className="panel-head">
        <h2>Wallet</h2>
        <span className={`chip ${ledger ? "good" : "warn"}`}>
          <span className={`dot ${ledger ? "good" : "warn"}`} />
          {assets ? (ledger ? `user ${userId}` : "ledger off") : "loading"}
        </span>
      </div>
      {balances.length > 0 ? (
        <table className="data-table assets-table">
          <thead>
            <tr>
              <th>Asset</th>
              <th className="num">Total</th>
              <th className="num">Free</th>
              <th className="num">Locked</th>
            </tr>
          </thead>
          <tbody>
            {balances.map((balance) => (
              <tr key={balance.asset}>
                <td className="asset-code">{balance.asset}</td>
                <td className="num mono">{formatAmount(addAmounts(balance.free, balance.locked))}</td>
                <td className="num mono">{formatAmount(balance.free)}</td>
                <td className="num mono">{formatAmount(balance.locked)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <div className="empty small">
          {assets
            ? ledger
              ? "No balances for this user."
              : "No ledger balance view is available."
            : "Loading balances…"}
        </div>
      )}
    </div>
  );
}
