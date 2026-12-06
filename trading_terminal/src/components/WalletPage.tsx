// Full wallet page: spot account, perp collateral, the spot↔perp bridge form
// and the durable transfer history. All amounts are exact ledger decimal
// strings; only validation and the position uPnL estimate use Number.

import { useEffect, useMemo, useState } from "react";
import { useWallet } from "../hooks/useWallet";
import { useMarketFeed } from "../hooks/useMarketFeed";
import type {
  DeskBackends,
  DeskBalance,
  DeskPerpPosition,
  DeskState,
} from "../lib/types";
import { addAmounts, formatAmount, formatAmountCompact } from "../lib/format";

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
  return direction === "withdraw" ? "To Spot" : "To Perp";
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

function fundingPercent(rate: number): string {
  if (!Number.isFinite(rate)) return "—";
  return `${(rate * 100).toFixed(4)}%`;
}

function countdown(target: number | undefined, now: number): string {
  if (!target || !Number.isFinite(target)) return "--:--:--";
  const remaining = Math.max(0, target - now);
  const total = Math.floor(remaining / 1000);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  return `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

function RiskPanel({ state, quote }: { state: DeskState | null; quote: string }) {
  const { markPrice } = useMarketFeed();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const risk = state?.perp?.risk ?? null;
  const funding = risk?.funding ?? null;
  const insurance = risk?.insurance ?? null;
  const positionRisk = state?.perp?.account_risk ?? null;
  const mark = Number(markPrice?.p ?? risk?.mark?.mark ?? 0);
  const openInterest = Number(risk?.open_interest ?? 0);
  const openInterestUsdt = mark > 0 ? openInterest * mark : null;
  const rate = Number(markPrice?.r ?? 0);
  const health = Number(positionRisk?.health ?? 0);
  const marginRatio = health > 0 ? 100 / health : null;
  return (
    <section className="risk-grid" aria-label="Perpetual risk and funding">
      <div className="risk-card">
        <div className="risk-card-head">
          <h3>Funding</h3>
          <span className="muted small">{countdown(markPrice?.T, now)}</span>
        </div>
        <div className="risk-value">{fundingPercent(rate)}</div>
        <div className="risk-rows">
          <span>Epoch</span>
          <strong className="mono">{funding?.epoch ?? "—"}</strong>
          <span>Interval</span>
          <strong className="mono">
            {funding ? `${(Number(funding.interval_ms) / 3_600_000).toFixed(0)}h` : "—"}
          </strong>
          <span>Cap</span>
          <strong className="mono">
            {funding ? `${(Number(funding.rate_cap) * 100).toFixed(4)}%` : "—"}
          </strong>
        </div>
      </div>
      <div className="risk-card">
        <div className="risk-card-head">
          <h3>Insurance pool</h3>
          <span className="badge neutral">{insurance ? `pool ${insurance.pool}` : "—"}</span>
        </div>
        <div className="risk-value">
          {insurance ? `${formatAmountCompact(insurance.balance, 2)} ${quote}` : "—"}
        </div>
        <div className="risk-rows">
          <span>Open interest</span>
          <strong className="mono">
            {Number.isFinite(openInterest) ? formatAmountCompact(String(openInterest), 4) : "—"}
          </strong>
          <span>OI value</span>
          <strong className="mono">
            {openInterestUsdt !== null ? `${formatAmountCompact(String(openInterestUsdt), 2)} ${quote}` : "—"}
          </strong>
          <span>Positions</span>
          <strong className="mono">{risk?.positions ?? "—"}</strong>
        </div>
      </div>
      <div className="risk-card">
        <div className="risk-card-head">
          <h3>Margin ratio</h3>
          <span className={`badge ${positionRisk ? (health >= 2 ? "good" : health >= 1.2 ? "warn" : "bad") : "neutral"}`}>
            {positionRisk ? (health >= 2 ? "healthy" : health >= 1.2 ? "watch" : "at risk") : "no position"}
          </span>
        </div>
        <div className="risk-value">
          {marginRatio !== null ? `${marginRatio.toFixed(2)}%` : "—"}
        </div>
        <div className="risk-rows">
          <span>Equity</span>
          <strong className="mono">
            {positionRisk ? `${formatAmountCompact(positionRisk.equity, 2)} ${quote}` : "—"}
          </strong>
          <span>Maintenance</span>
          <strong className="mono">
            {positionRisk ? `${formatAmountCompact(positionRisk.maintenance_margin, 2)} ${quote}` : "—"}
          </strong>
          <span>Liq. price</span>
          <strong className="mono">
            {positionRisk ? formatAmountCompact(positionRisk.liquidation_price, 2) : "—"}
          </strong>
        </div>
      </div>
      <div className="risk-card">
        <div className="risk-card-head">
          <h3>ADL rank</h3>
          <span className="muted small">higher = earlier</span>
        </div>
        <div className="risk-value">
          {positionRisk ? Number(positionRisk.adl_rank).toFixed(4) : "—"}
        </div>
        <div className="risk-rows">
          <span>Funding index</span>
          <strong className="mono">
            {funding ? formatAmountCompact(funding.index, 6) : "—"}
          </strong>
          <span>Mark source</span>
          <strong className="mono">
            {markPrice ? (markPrice.healthy === false ? "unhealthy" : "live") : "waiting"}
          </strong>
          <span>Mark age</span>
          <strong className="mono">
            {markPrice?.E ? `${Math.max(0, Math.round((now - markPrice.E) / 1000))}s` : "—"}
          </strong>
        </div>
      </div>
    </section>
  );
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

  // Ledger accounts are shared across markets: the same USDT account is
  // returned by every spot target. Deduplicate by (account type, asset) so the
  // overview shows each balance once instead of one row per trading symbol.
  const accountRows = useMemo(() => {
    const rows = new Map<
      string,
      { account: "Spot" | "Perpetual"; asset: string; free: string; locked: string }
    >();
    for (const target of wallet.targets) {
      const assets = wallet.assetsByTarget[target.id];
      if (!assets?.balances.length) continue;
      const account = target.product === "perpetual" ? "Perpetual" : "Spot";
      for (const balance of assets.balances) {
        const key = `${account}:${balance.asset}`;
        if (rows.has(key)) continue;
        rows.set(key, {
          account,
          asset: balance.asset,
          free: balance.free,
          locked: balance.locked,
        });
      }
    }
    return [...rows.values()].sort((left, right) => {
      if (left.account !== right.account) return left.account === "Spot" ? -1 : 1;
      return left.asset.localeCompare(right.asset);
    });
  }, [wallet.assetsByTarget, wallet.targets]);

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
        text: `Transfer ${shortId(result.transfer_id)} submitted (${result.state}); the state updates below.`,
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
          <p>Collateral, spot balances and spot ↔ perp transfers.</p>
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
                <span className="mono" title={formatAmount(balance.free)}>
                  {formatAmountCompact(balance.free)}
                </span>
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
                <span className="mono" title={formatAmount(balance.free)}>
                  {formatAmountCompact(balance.free)}
                </span>
              </div>
            ))
          ) : (
            <div className="empty small">No perp collateral for this user.</div>
          )}
          <div className="wallet-card-foot muted small">
            {openPositions.length} open position{openPositions.length === 1 ? "" : "s"} ·
            margin {formatAmountCompact(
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
          <div className="wallet-total" title={formatAmount(totalCollateral)}>
            {formatAmountCompact(totalCollateral, 2)}
          </div>
          <div className="wallet-split">
            <span>
              spot{" "}
              <strong className="mono" title={formatAmount(spotQuote?.free ?? "0")}>
                {formatAmountCompact(spotQuote?.free ?? "0")}
              </strong>
            </span>
            <span>
              perp{" "}
              <strong className="mono" title={formatAmount(perpQuote?.free ?? "0")}>
                {formatAmountCompact(perpQuote?.free ?? "0")}
              </strong>
            </span>
          </div>
          <div className="wallet-card-foot muted small">
            {wallet.spotTarget && wallet.perpTarget
              ? `${wallet.spotTarget.id} ↔ ${wallet.perpTarget.id}`
              : "configure a spot and perpetual target"}
          </div>
        </section>
      </div>

      <RiskPanel state={wallet.perpState} quote={quote} />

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
                To Perp <span>Spot → Perp</span>
              </button>
              <button
                type="button"
                className={direction === "withdraw" ? "active" : ""}
                onClick={() => setDirection("withdraw")}
              >
                To Spot <span>Perp → Spot</span>
              </button>
            </div>

            <div className="wallet-transfer-columns">
              <div className="wallet-transfer-side">
                <span className="muted small">From</span>
                <strong>{direction === "deposit" ? "Spot account" : "Perp collateral"}</strong>
                <span className="mono small">
                  {formatAmountCompact(source?.free ?? "0")} {quote} free
                </span>
              </div>
              <div className="wallet-transfer-arrow">→</div>
              <div className="wallet-transfer-side">
                <span className="muted small">To</span>
                <strong>{direction === "deposit" ? "Perp collateral" : "Spot account"}</strong>
                <span className="mono small">
                  {formatAmountCompact(destination?.free ?? "0")} {quote} free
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
                    ? `Transfer to Perp`
                    : `Transfer to Spot`}
              </button>
              <span className="muted small">
                No fee · the transfer worker applies it asynchronously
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
                          {directionLabel(entry.direction)}
                        </span>
                      </td>
                      <td className="num mono" title={formatAmount(entry.amount)}>
                        {formatAmountCompact(entry.amount)} {quote}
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
                  <th className="num">Mark</th>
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
                        <td className="num mono" title={formatAmount(entry.position.size)}>
                          {formatAmountCompact(entry.position.size)}
                        </td>
                        <td className="num mono" title={formatAmount(entry.position.entry_price)}>
                          {formatAmountCompact(entry.position.entry_price)}
                        </td>
                        <td className="num mono" title={entry.mark?.mark ? formatAmount(entry.mark.mark) : undefined}>
                          {entry.mark?.mark ? formatAmountCompact(entry.mark.mark) : "—"}
                        </td>
                        <td className="num mono" title={formatAmount(entry.position.margin)}>
                          {formatAmountCompact(entry.position.margin)}
                        </td>
                        <td className="num mono" title={formatAmount(entry.position.liquidation_price)}>
                          {formatAmountCompact(entry.position.liquidation_price)}
                        </td>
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
              <span className="muted small">shared ledger · user {userId}</span>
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
                  {accountRows.length === 0 ? (
                    <tr>
                      <td colSpan={4} className="empty small">
                        {wallet.loading ? "Loading balances…" : "No ledger balances for this user."}
                      </td>
                    </tr>
                  ) : (
                    accountRows.map((row) => (
                      <tr key={`${row.account}-${row.asset}`}>
                        <td>
                          {row.account}
                          <span className="muted small">
                            {" "}· {row.account === "Perpetual" ? "collateral" : "cash"}
                          </span>
                        </td>
                        <td className="wallet-asset">{row.asset}</td>
                        <td className="num mono" title={formatAmount(row.free)}>
                          {formatAmountCompact(row.free)}
                        </td>
                        <td className="num mono" title={formatAmount(row.locked)}>
                          {formatAmountCompact(row.locked)}
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </div>
            <div className="wallet-card-foot muted small">
              Balances are shared across markets and shown once per account.
            </div>
          </section>
        </aside>
      </div>
    </main>
  );
}
