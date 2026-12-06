// Full wallet page: spot account, perp collateral, the spot↔perp bridge form
// and the durable transfer history. All amounts are exact ledger decimal
// strings; only validation and the position uPnL estimate use Number.

import { useMemo, useState } from "react";
import { useWallet } from "../hooks/useWallet";
import type { DeskBackends, DeskBalance, DeskPerpPosition } from "../lib/types";
import { addAmounts, formatAmount } from "../lib/format";

interface Props {
  backends: DeskBackends | null;
  userId: number;
  onUserId: (id: number) => void;
}

type Direction = "deposit" | "withdraw";
type DirectionFilter = "all" | Direction;

function stateTone(state: string): string {
  if (state === "complete") return "good";
  if (state === "failed") return "bad";
  return "warn";
}

function directionLabel(direction: string): string {
  return direction === "withdraw" ? "Perp → Spot" : "Spot → Perp";
}

function directionShort(direction: string): string {
  return direction === "withdraw" ? "Withdraw" : "Deposit";
}

function shortId(id: string): string {
  return id.length > 12 ? `…${id.slice(-10)}` : id;
}

function timeOf(ms: number): string {
  if (!ms) return "—";
  try {
    return new Date(ms).toLocaleString();
  } catch {
    return String(ms);
  }
}

function balanceRow(
  balances: DeskBalance[],
  asset: string,
): DeskBalance | null {
  return balances.find((balance) => balance.asset === asset) ?? balances[0] ?? null;
}

function positionUpnl(entry: DeskPerpPosition): number | null {
  const size = Number(entry.position.size);
  const mark = Number(entry.mark?.mark ?? 0);
  const open = Number(entry.position.entry_price);
  if (!Number.isFinite(size) || size === 0 || !Number.isFinite(mark) || mark <= 0) {
    return null;
  }
  return (mark - open) * size;
}

function signClass(value: number): string {
  return value > 0 ? "buy" : value < 0 ? "sell" : "";
}

export function WalletPage({ backends, userId, onUserId }: Props) {
  const wallet = useWallet(backends, userId);
  const [direction, setDirection] = useState<Direction>("deposit");
  const [amount, setAmount] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<{ tone: string; text: string } | null>(null);
  const [filter, setFilter] = useState<DirectionFilter>("all");

  const quote = wallet.perpAssets?.balances[0]?.asset ?? "USDT";
  const spotQuote = wallet.spotAssets
    ? balanceRow(wallet.spotAssets.balances, quote)
    : null;
  const perpQuote = wallet.perpAssets
    ? balanceRow(wallet.perpAssets.balances, quote)
    : null;
  const source = direction === "deposit" ? spotQuote : perpQuote;
  const destination = direction === "deposit" ? perpQuote : spotQuote;
  const sourceFree = Number(source?.free ?? "0");
  const maxAmount = source?.free ?? "0";
  const ledgerReady =
    wallet.perpAssets?.enforced === true && wallet.perpAssets?.ledger === true;
  const filteredTransfers = useMemo(
    () =>
      filter === "all"
        ? wallet.transfers
        : wallet.transfers.filter((entry) => entry.direction === filter),
    [filter, wallet.transfers],
  );
  const openPositions = wallet.positions.filter(
    (entry) => Number(entry.position.size) !== 0,
  );
  const totalCollateral = addAmounts(
    spotQuote?.free ?? "0",
    perpQuote?.free ?? "0",
  );

  const submit = async () => {
    const value = amount.trim();
    if (!value || !(Number(value) > 0)) {
      setNotice({ tone: "warn", text: "Enter a positive amount." });
      return;
    }
    if (Number.isFinite(sourceFree) && Number(value) > sourceFree) {
      setNotice({
        tone: "bad",
        text: `Amount exceeds the available ${source?.asset ?? quote} balance.`,
      });
      return;
    }
    setBusy(true);
    setNotice(null);
    try {
      const result = await wallet.transfer(direction, value);
      setNotice({
        tone: "good",
        text: `${directionShort(direction)} ${shortId(result.transfer_id)} submitted (${result.state}); the bridge state updates below.`,
      });
      setAmount("");
    } catch (error) {
      setNotice({
        tone: "bad",
        text: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <main className="wallet-page">
      <div className="wallet-page-head">
        <div>
          <h1>Wallet</h1>
          <p>Collateral, spot balances and the spot ↔ perp bridge.</p>
        </div>
        <label className="wallet-user">
          user
          <input
            type="number"
            min={0}
            value={Number.isNaN(userId) ? 0 : userId}
            onChange={(event) =>
              onUserId(Math.max(0, Math.floor(Number(event.target.value) || 0)))
            }
          />
        </label>
        <div className="wallet-updated muted small">
          {wallet.updatedAt
            ? `updated ${new Date(wallet.updatedAt).toLocaleTimeString()}`
            : wallet.loading
              ? "loading…"
              : "not updated"}
          <button
            type="button"
            className="wallet-refresh"
            disabled={wallet.refreshing}
            onClick={() => wallet.refresh()}
          >
            {wallet.refreshing ? "refreshing…" : "Refresh"}
          </button>
        </div>
      </div>

      {wallet.error ? <div className="wallet-error">{wallet.error}</div> : null}
      {wallet.perpTargets.length > 1 ? (
        <div className="wallet-target-row">
          <span className="muted small">Perpetual account</span>
          <select
            value={wallet.perpTarget?.id ?? ""}
            onChange={(event) => wallet.setPerpTarget(event.target.value)}
          >
            {wallet.perpTargets.map((target) => (
              <option key={target.id} value={target.id}>
                {target.label ?? target.id}
              </option>
            ))}
          </select>
        </div>
      ) : null}

      <div className="wallet-summary-grid">
        <section className="wallet-card">
          <div className="wallet-card-head">
            <h3>Spot account</h3>
            <span className="badge">{wallet.spotTarget?.label ?? wallet.spotTarget?.id ?? "spot"}</span>
          </div>
          {wallet.spotAssets?.balances.length ? (
            wallet.spotAssets.balances.map((balance) => (
              <div className="wallet-balance-row" key={balance.asset}>
                <span className="wallet-asset">{balance.asset}</span>
                <span className="mono">{formatAmount(balance.free)}</span>
              </div>
            ))
          ) : (
            <div className="empty small">No spot balance view.</div>
          )}
          <div className="wallet-card-foot muted small">
            free · {wallet.spotAssets?.source_target ?? "ledger"}
          </div>
        </section>

        <section className="wallet-card">
          <div className="wallet-card-head">
            <h3>Perp collateral</h3>
            <span className={`badge ${ledgerReady ? "good" : "warn"}`}>
              {ledgerReady ? "enforced" : "ledger off"}
            </span>
          </div>
          {wallet.perpAssets?.balances.length ? (
            wallet.perpAssets.balances.map((balance) => (
              <div className="wallet-balance-row" key={balance.asset}>
                <span className="wallet-asset">{balance.asset}</span>
                <span className="mono">{formatAmount(balance.free)}</span>
              </div>
            ))
          ) : (
            <div className="empty small">No perp collateral for this user.</div>
          )}
          <div className="wallet-card-foot muted small">
            {openPositions.length} open position{openPositions.length === 1 ? "" : "s"} ·
            margin {formatAmount(
              openPositions
                .reduce((sum, entry) => sum + Number(entry.position.margin), 0)
                .toFixed(6),
            )}
          </div>
        </section>

        <section className="wallet-card wallet-total-card">
          <div className="wallet-card-head">
            <h3>Bridge available</h3>
            <span className="badge neutral">{quote}</span>
          </div>
          <div className="wallet-total">{formatAmount(totalCollateral)}</div>
          <div className="wallet-split">
            <span>
              spot <strong className="mono">{formatAmount(spotQuote?.free ?? "0")}</strong>
            </span>
            <span>
              perp <strong className="mono">{formatAmount(perpQuote?.free ?? "0")}</strong>
            </span>
          </div>
          <div className="wallet-card-foot muted small">
            {wallet.spotTarget && wallet.perpTarget
              ? `${wallet.spotTarget.id} ↔ ${wallet.perpTarget.id}`
              : "configure a spot and perpetual target"}
          </div>
        </section>
      </div>

      <section className="panel wallet-transfer-panel">
        <div className="panel-head">
          <h2>Fund transfer</h2>
          <span className="muted small">spot escrow ↔ perp ledger</span>
        </div>
        {wallet.perpTarget ? (
          <div className="wallet-transfer-body">
            <div className="wallet-direction" role="group" aria-label="Transfer direction">
              <button
                type="button"
                className={direction === "deposit" ? "active" : ""}
                onClick={() => setDirection("deposit")}
              >
                Deposit <span>Spot → Perp</span>
              </button>
              <button
                type="button"
                className={direction === "withdraw" ? "active" : ""}
                onClick={() => setDirection("withdraw")}
              >
                Withdraw <span>Perp → Spot</span>
              </button>
            </div>

            <div className="wallet-transfer-columns">
              <div className="wallet-transfer-side">
                <span className="muted small">From</span>
                <strong>{direction === "deposit" ? "Spot account" : "Perp collateral"}</strong>
                <span className="mono small">
                  {formatAmount(source?.free ?? "0")} {quote} free
                </span>
              </div>
              <div className="wallet-transfer-arrow">→</div>
              <div className="wallet-transfer-side">
                <span className="muted small">To</span>
                <strong>{direction === "deposit" ? "Perp collateral" : "Spot account"}</strong>
                <span className="mono small">
                  {formatAmount(destination?.free ?? "0")} {quote} free
                </span>
              </div>
            </div>

            <label className="wallet-amount">
              <span className="muted small">Amount</span>
              <div>
                <input
                  value={amount}
                  inputMode="decimal"
                  placeholder={`${quote} amount`}
                  disabled={!ledgerReady || busy}
                  onChange={(event) => setAmount(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") void submit();
                  }}
                />
                <span className="muted small">{quote}</span>
                <button
                  type="button"
                  className="ghost"
                  disabled={!ledgerReady || busy || !(sourceFree > 0)}
                  onClick={() => setAmount(maxAmount)}
                >
                  Max
                </button>
              </div>
            </label>

            <div className="wallet-submit-row">
              <button
                type="button"
                className="wallet-submit"
                disabled={!ledgerReady || busy}
                onClick={() => void submit()}
              >
                {busy
                  ? "Submitting…"
                  : direction === "deposit"
                    ? `Deposit ${quote}`
                    : `Withdraw ${quote}`}
              </button>
              <span className="muted small">
                No fee · bridge worker applies it asynchronously
              </span>
            </div>

            {notice ? (
              <div className={`wallet-notice ${notice.tone}`}>{notice.text}</div>
            ) : null}
            {!ledgerReady ? (
              <div className="wallet-notice warn">
                Ledger enforcement is off for this target; transfers are disabled.
              </div>
            ) : null}
          </div>
        ) : (
          <div className="empty small">No perpetual target is configured.</div>
        )}
      </section>

      <div className="wallet-lower-grid">
        <section className="panel wallet-history-panel">
          <div className="panel-head">
            <h2>Asset history</h2>
            <div className="wallet-filters" role="group" aria-label="Transfer filter">
              {(["all", "deposit", "withdraw"] as const).map((value) => (
                <button
                  key={value}
                  type="button"
                  className={filter === value ? "active" : ""}
                  onClick={() => setFilter(value)}
                >
                  {value === "all" ? "All" : directionShort(value)}
                </button>
              ))}
            </div>
          </div>
          <div className="wallet-history-scroll">
            <table className="wallet-table">
              <thead>
                <tr>
                  <th>Time</th>
                  <th>Transfer</th>
                  <th>Direction</th>
                  <th className="num">Amount</th>
                  <th>State</th>
                  <th>Updated</th>
                  <th>Reason</th>
                </tr>
              </thead>
              <tbody>
                {filteredTransfers.length === 0 ? (
                  <tr>
                    <td colSpan={7} className="empty small">
                      {wallet.transfers.length === 0
                        ? "No transfers yet."
                        : "No transfers match this filter."}
                    </td>
                  </tr>
                ) : (
                  filteredTransfers.map((entry) => (
                    <tr key={entry.transfer_id}>
                      <td className="mono muted">{timeOf(entry.created_ms)}</td>
                      <td className="mono" title={entry.transfer_id}>
                        {shortId(entry.transfer_id)}
                      </td>
                      <td>
                        <span className={`wallet-direction-tag ${entry.direction}`}>
                          {directionShort(entry.direction)}
                        </span>
                        <span className="muted small"> {directionLabel(entry.direction)}</span>
                      </td>
                      <td className="num mono">
                        {formatAmount(entry.amount)} {quote}
                      </td>
                      <td>
                        <span className={`badge ${stateTone(entry.state)}`}>
                          {entry.state}
                        </span>
                      </td>
                      <td className="mono muted">{timeOf(entry.updated_ms)}</td>
                      <td className="wallet-reason" title={entry.reason}>
                        {entry.reason || "—"}
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
        </section>

        <aside className="wallet-side-column">
          <section className="panel wallet-positions-panel">
            <div className="panel-head">
              <h2>Perp positions</h2>
              <span className="muted small">{openPositions.length} open</span>
            </div>
            <table className="wallet-table compact">
              <thead>
                <tr>
                  <th>Side</th>
                  <th className="num">Size</th>
                  <th className="num">Entry</th>
                  <th className="num">Margin</th>
                  <th className="num">Liq.</th>
                  <th className="num">uPnL</th>
                </tr>
              </thead>
              <tbody>
                {openPositions.length === 0 ? (
                  <tr>
                    <td colSpan={6} className="empty small">No open positions.</td>
                  </tr>
                ) : (
                  openPositions.map((entry) => {
                    const size = Number(entry.position.size);
                    const upnl = positionUpnl(entry);
                    return (
                      <tr key={`${entry.position.user}-${entry.position.instrument}`}>
                        <td className={size > 0 ? "buy" : "sell"}>
                          {size > 0 ? "Long" : "Short"}
                        </td>
                        <td className="num mono">{formatAmount(entry.position.size)}</td>
                        <td className="num mono">{formatAmount(entry.position.entry_price)}</td>
                        <td className="num mono">{formatAmount(entry.position.margin)}</td>
                        <td className="num mono">{formatAmount(entry.position.liquidation_price)}</td>
                        <td className={`num mono ${upnl === null ? "" : signClass(upnl)}`}>
                          {upnl === null ? "—" : upnl.toFixed(4)}
                        </td>
                      </tr>
                    );
                  })
                )}
              </tbody>
            </table>
          </section>

          <section className="panel wallet-all-panel">
            <div className="panel-head">
              <h2>All accounts</h2>
              <span className="muted small">user {userId}</span>
            </div>
            <div className="wallet-history-scroll">
              <table className="wallet-table compact">
                <thead>
                  <tr>
                    <th>Account</th>
                    <th>Asset</th>
                    <th className="num">Free</th>
                    <th className="num">Locked</th>
                  </tr>
                </thead>
                <tbody>
                  {wallet.targets.flatMap((target) => {
                    const assets = wallet.assetsByTarget[target.id];
                    if (!assets || assets.balances.length === 0) {
                      return [
                        <tr key={`${target.id}-none`}>
                          <td>
                            {target.label ?? target.id}
                            <span className="muted small"> · {target.product ?? "spot"}</span>
                          </td>
                          <td colSpan={3} className="empty small">
                            {assets?.ledger === false ? "ledger off" : "no balance"}
                          </td>
                        </tr>,
                      ];
                    }
                    return assets.balances.map((balance) => (
                      <tr key={`${target.id}-${balance.asset}`}>
                        <td>
                          {target.label ?? target.id}
                          <span className="muted small"> · {target.product ?? "spot"}</span>
                        </td>
                        <td className="wallet-asset">{balance.asset}</td>
                        <td className="num mono">{formatAmount(balance.free)}</td>
                        <td className="num mono">{formatAmount(balance.locked)}</td>
                      </tr>
                    ));
                  })}
                </tbody>
              </table>
            </div>
          </section>
        </aside>
      </div>
    </main>
  );
}
