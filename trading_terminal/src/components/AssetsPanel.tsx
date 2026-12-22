// Binance-style wallet strip above the ticket. The ledger is the authority,
// so a target without `ledgerAddr` shows "ledger off" instead of the desk's
// demo freeze estimate. `free` is available, `locked` is held for orders.

import { useMemo, useState } from "react";
import type { DeskSnapshot } from "../hooks/useDesk";
import { humanizeDeskError } from "../lib/deskErrors";
import { addAmounts, formatAmount, formatAmountCompact } from "../lib/format";
import {
  floorMaxAmount,
  friendlyTransferError,
  legStateLabel,
  transferStateTone,
  validateTransferAmount,
} from "../lib/transfers";

interface Props {
  desk: DeskSnapshot;
  userId: number;
}

function shortId(id: string): string {
  return id.length > 8 ? `…${id.slice(-8)}` : id;
}

export function AssetsPanel({ desk, userId }: Props) {
  const assets = desk.assets;
  const balances = assets?.balances ?? [];
  const ledger = assets?.ledger === true;
  const isPerp = desk.isPerp;
  const isDelivery = desk.isDelivery;
  const derivativeProduct = isDelivery ? "delivery" : "perpetual";
  const asset =
    balances[0]?.asset ??
    (isDelivery ? desk.state?.symbol.config?.base_asset.code : undefined) ??
    (isDelivery ? "base" : "USDT");
  const decimals = useMemo(() => {
    const target = desk.backends?.targets.find(
      (entry) => entry.product === derivativeProduct,
    );
    if (isDelivery) return 8;
    return target?.quote_decimals ?? 2;
  }, [desk.backends, derivativeProduct, isDelivery]);
  const [amount, setAmount] = useState("");
  const [busy, setBusy] = useState(false);
  const [hint, setHint] = useState<string | null>(null);
  // The BFF attaches the shared spot escrow balances to the perp asset frame,
  // so the bridge source balance arrives over the private socket (no poll).
  const spotBalances = isPerp ? (assets?.spot_balances ?? []) : [];
  const transfers = desk.transfers.slice(0, 8);

  const sourceBalance = (direction: "deposit" | "withdraw"): string => {
    if (direction === "withdraw") return balances[0]?.free ?? "0";
    return (
      spotBalances.find((balance) => balance.asset === asset)?.free ?? "0"
    );
  };
  const maxFor = (direction: "deposit" | "withdraw") =>
    floorMaxAmount(sourceBalance(direction), decimals);

  const transfer = async (direction: "deposit" | "withdraw") => {
    const validation = validateTransferAmount(
      amount,
      sourceBalance(direction),
      asset,
      decimals,
    );
    if (!validation.valid || !validation.normalized) {
      setHint(validation.error ?? "Enter a valid amount.");
      return;
    }
    setBusy(true);
    setHint(null);
    try {
      const result = await desk.walletTransfer(direction, validation.normalized);
      const label = legStateLabel(result.state);
      setHint(
        result.message
          ? `${shortId(result.transfer_id)} · ${label} · ${humanizeDeskError(result.message)}`
          : `${shortId(result.transfer_id)} · ${label}; the history below updates as the bridge settles.`,
      );
      setAmount("");
    } catch (error) {
      setHint(friendlyTransferError(error));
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
            <span className="muted small">
              spot escrow ↔ {isDelivery ? "delivery" : "perp"}
            </span>
          </div>
          <div className="wallet-bridge-controls">
            <input
              value={amount}
              inputMode="decimal"
              placeholder={`${asset} amount`}
              aria-label="Collateral transfer amount"
              disabled={!ledger || busy}
              onChange={(event) => {
                setAmount(event.target.value);
                setHint(null);
              }}
            />
            <button
              type="button"
              className="ghost"
              disabled={!ledger || busy || maxFor("deposit") === "0"}
              title={`Max spot ${maxFor("deposit")} ${asset}`}
              onClick={() => {
                setAmount(maxFor("deposit"));
                setHint(null);
              }}
            >
              Max spot
            </button>
            <button
              type="button"
              className="ghost"
              disabled={!ledger || busy || maxFor("withdraw") === "0"}
              title={`Max ${isDelivery ? "delivery" : "perp"} ${maxFor("withdraw")} ${asset}`}
              onClick={() => {
                setAmount(maxFor("withdraw"));
                setHint(null);
              }}
            >
              Max {isDelivery ? "delivery" : "perp"}
            </button>
            <button type="button" disabled={!ledger || busy} onClick={() => void transfer("deposit")}>
              To {isDelivery ? "Delivery" : "Perp"}
            </button>
            <button type="button" className="ghost" disabled={!ledger || busy} onClick={() => void transfer("withdraw")}>
              To Spot
            </button>
          </div>
          <div className="muted small wallet-hint" role="status" aria-live="polite">
            {hint ??
              `Spot ${asset} available ${formatAmountCompact(sourceBalance("deposit"), decimals)} · ${isDelivery ? "delivery" : "perp"} available ${formatAmountCompact(sourceBalance("withdraw"), decimals)}`}
          </div>
          <table className="data-table assets-table transfer-table">
            <thead>
              <tr>
                <th>Transfer</th>
                <th>Dir</th>
                <th className="num">Amount</th>
                <th>State</th>
                <th>Reason</th>
              </tr>
            </thead>
            <tbody>
              {transfers.length === 0 ? (
                <tr>
                  <td colSpan={5} className="empty small">No transfers yet</td>
                </tr>
              ) : (
                transfers.map((entry) => (
                  <tr key={entry.transfer_id}>
                    <td className="mono muted">{entry.transfer_id.slice(-8)}</td>
                    <td>{entry.direction}</td>
                    <td className="num mono" title={formatAmount(entry.amount)}>
                      {formatAmountCompact(entry.amount, decimals)}
                    </td>
                    <td>
                      <span
                        className={`badge ${transferStateTone(entry.state)}`}
                        title={entry.state}
                      >
                        {legStateLabel(entry.state)}
                      </span>
                    </td>
                    <td className="small" title={entry.reason}>
                      {entry.reason ? humanizeDeskError(entry.reason) : "—"}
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
