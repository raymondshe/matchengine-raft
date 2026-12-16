// Binance-style wallet strip above the ticket. The ledger is the authority,
// so a target without `ledgerAddr` shows "ledger off" instead of the desk's
// demo freeze estimate. `free` is available, `locked` is held for orders.

import { useState } from "react";
import type { DeskSnapshot } from "../hooks/useDesk";
import { addAmounts, formatAmount, formatAmountCompact } from "../lib/format";

interface Props {
  desk: DeskSnapshot;
  userId: number;
}

export function AssetsPanel({ desk, userId }: Props) {
  const assets = desk.assets;
  const balances = assets?.balances ?? [];
  const ledger = assets?.ledger === true;
  const isPerp = desk.isPerp;
  const asset = balances[0]?.asset ?? "USDT";
  const [amount, setAmount] = useState("");
  const [busy, setBusy] = useState(false);
  const [hint, setHint] = useState<string | null>(null);
  const transfers = desk.transfers.slice(0, 8);

  const transfer = async (direction: "deposit" | "withdraw") => {
    const value = amount.trim();
    if (!value) {
      setHint("Enter an amount first.");
      return;
    }
    setBusy(true);
    setHint(null);
    try {
      const result = await desk.walletTransfer(direction, value);
      setHint(`Transfer ${result.transfer_id.slice(-8)} submitted; the state updates below.`);
      setAmount("");
    } catch (error) {
      setHint(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="panel assets-panel">
      <div className="panel-head">
        <h2>Wallet</h2>
        <span className={`chip ${ledger ? "good" : "warn"}`}>
          <span className={`dot ${ledger ? "good" : "warn"}`} />
          {assets ? (ledger ? `user ${userId}` : "unavailable") : "loading"}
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
                <td className="num mono" title={formatAmount(addAmounts(balance.free, balance.locked))}>
                  {formatAmountCompact(addAmounts(balance.free, balance.locked))}
                </td>
                <td className="num mono" title={formatAmount(balance.free)}>
                  {formatAmountCompact(balance.free)}
                </td>
                <td className="num mono" title={formatAmount(balance.locked)}>
                  {formatAmountCompact(balance.locked)}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <div className="empty small">
          {assets
            ? ledger
              ? "No balances for this user."
              : "No balance view is available for this market."
            : "Loading balances…"}
        </div>
      )}

      {isPerp ? (
        <div className="wallet-bridge">
          <div className="wallet-bridge-head">
            <span className="muted small">Collateral transfer</span>
            <span className="muted small">spot escrow ↔ perp</span>
          </div>
          <div className="wallet-bridge-controls">
            <input
              value={amount}
              inputMode="decimal"
              placeholder={`${asset} amount`}
              disabled={!ledger || busy}
              onChange={(event) => setAmount(event.target.value)}
            />
            <button type="button" disabled={!ledger || busy} onClick={() => void transfer("deposit")}>
              To Perp
            </button>
            <button type="button" className="ghost" disabled={!ledger || busy} onClick={() => void transfer("withdraw")}>
              To Spot
            </button>
          </div>
          <div className="muted small wallet-hint">
            {hint ?? "Transfer USDT between the spot account and perp collateral."}
          </div>
          <table className="data-table assets-table transfer-table">
            <thead>
              <tr>
                <th>Transfer</th>
                <th>Dir</th>
                <th className="num">Amount</th>
                <th>State</th>
              </tr>
            </thead>
            <tbody>
              {transfers.length === 0 ? (
                <tr>
                  <td colSpan={4} className="empty small">No transfers yet</td>
                </tr>
              ) : (
                transfers.map((entry) => (
                  <tr key={entry.transfer_id}>
                    <td className="mono muted">{entry.transfer_id.slice(-8)}</td>
                    <td>{entry.direction}</td>
                    <td className="num mono" title={formatAmount(entry.amount)}>
                      {formatAmountCompact(entry.amount)}
                    </td>
                    <td>
                      <span className={`badge ${entry.state === "complete" ? "good" : entry.state === "failed" ? "bad" : "warn"}`}>
                        {entry.state}
                      </span>
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      ) : null}
    </div>
  );
}
