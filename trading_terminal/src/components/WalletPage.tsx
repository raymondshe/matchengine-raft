// Full wallet page: spot, perpetual and options accounts, the unified
// collateral-transfer form and durable transfer history. All amounts are
// exact ledger decimal strings; only validation and the position uPnL
// estimate use Number.

import { useEffect, useMemo, useState } from "react";
import { useWallet } from "../hooks/useWallet";
import { useMarketFeed } from "../hooks/useMarketFeed";
import type {
  DeskAssets,
  DeskBackends,
  DeskPerpPosition,
  DeskState,
  DeskTransferAccount,
  DeskWalletTransfer,
} from "../lib/types";
import { formatAmount, formatAmountCompact } from "../lib/format";
import {
  displayForInfo,
  formatSymbolPrice,
  formatSymbolQuantity,
  formatSymbolQuote,
} from "../lib/symbolFormat";

interface Props {
  backends: DeskBackends | null;
  /** Set while the target catalog is unavailable and nothing is cached. */
  catalogError?: string | null;
  userId: number;
  activeTarget?: string | null;
  activeAssets?: DeskAssets | null;
}

type DirectionFilter = "all" | "deposit" | "withdraw";

const ACCOUNTS: DeskTransferAccount[] = ["spot", "perp", "options"];

function stateTone(state: string): string {
  if (state === "complete") return "good";
  if (state === "failed") return "bad";
  return "warn";
}

function accountShort(account: DeskTransferAccount): string {
  if (account === "perp") return "Perp";
  if (account === "options") return "Options";
  return "Spot";
}

function accountTitle(account: DeskTransferAccount): string {
  if (account === "perp") return "Perpetual collateral";
  if (account === "options") return "Options collateral";
  return "Spot account";
}

function routeLabel(entry: DeskWalletTransfer): string {
  const derivative = (entry.account ?? "perp") as DeskTransferAccount;
  const from =
    entry.from ?? (entry.direction === "withdraw" ? derivative : "spot");
  const to =
    entry.to ?? (entry.direction === "withdraw" ? "spot" : derivative);
  return `${accountShort(from)} → ${accountShort(to)}`;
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
            {positionRisk ? formatAmountCompact(positionRisk.maintenance_margin, 2) : "—"}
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

export function WalletPage({
  backends,
  catalogError = null,
  userId,
  activeTarget = null,
  activeAssets = null,
}: Props) {
  const wallet = useWallet(backends, userId, activeTarget, activeAssets);
  const { symbols } = useMarketFeed();
  const [from, setFrom] = useState<DeskTransferAccount>("spot");
  const [to, setTo] = useState<DeskTransferAccount>("perp");
  const [amount, setAmount] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<{ tone: string; text: string } | null>(null);
  const [filter, setFilter] = useState<DirectionFilter>("all");

  const perpQuote = wallet.perpAssets?.balances[0] ?? null;
  const optionsQuote = wallet.optionsAssets?.balances[0] ?? null;
  const perpAsset = perpQuote?.asset ?? "USDT";
  const optionsAsset = optionsQuote?.asset ?? "USD";
  const perpSymbolId = activeTarget ?? wallet.perpTarget?.id ?? null;
  const positionDisplay = useMemo(
    () => displayForInfo(symbols.find((entry) => entry.symbol === perpSymbolId)),
    [symbols, perpSymbolId],
  );

  // Fall back to the configured derivative account when the default target
  // is absent.
  useEffect(() => {
    if (to === "perp" && !wallet.perpTarget && wallet.optionsTarget) {
      setTo("options");
    }
    if (to === "options" && !wallet.optionsTarget && wallet.perpTarget) {
      setTo("perp");
    }
  }, [to, wallet.perpTarget, wallet.optionsTarget]);

  const accountPresent = (account: DeskTransferAccount): boolean => {
    if (account === "spot") return Boolean(wallet.spotTarget);
    if (account === "perp") return Boolean(wallet.perpTarget);
    return Boolean(wallet.optionsTarget);
  };
  const accountReady = (account: DeskTransferAccount): boolean => {
    if (account === "spot") return wallet.spotAssets?.ledger === true;
    if (account === "perp") return wallet.perpAssets?.ledger === true;
    return wallet.optionsAssets?.ledger === true;
  };

  const derivativeAsset = (account: DeskTransferAccount): string | null => {
    if (account === "perp") return perpQuote?.asset ?? null;
    if (account === "options") return optionsQuote?.asset ?? null;
    return null;
  };
  // The asset follows the derivative account. Spot is the source/destination
  // for that same asset (USDT for the perp, USD for options).
  const moveAsset =
    from === "spot"
      ? derivativeAsset(to) ?? optionsAsset
      : derivativeAsset(from) ?? perpAsset;
  const sourceBalance =
    from === "spot"
      ? wallet.spotBalances.find((balance) => balance.asset === moveAsset) ?? null
      : from === "perp"
        ? perpQuote
        : optionsQuote;
  const destinationBalance =
    to === "spot"
      ? wallet.spotBalances.find((balance) => balance.asset === moveAsset) ?? null
      : to === "perp"
        ? perpQuote
        : optionsQuote;
  // Each side keeps its own asset label. They match for a valid route; a
  // perp<->options mismatch shows USDT vs USD instead of mislabeling one side.
  const sourceAsset =
    from === "spot" ? moveAsset : from === "perp" ? perpAsset : optionsAsset;
  const destinationAsset =
    to === "spot" ? moveAsset : to === "perp" ? perpAsset : optionsAsset;
  const sourceFree = Number(sourceBalance?.free ?? "0");
  const maxAmount = sourceBalance?.free ?? "0";

  const crossDerivative =
    (from === "perp" && to === "options") ||
    (from === "options" && to === "perp");
  const assetMismatch =
    crossDerivative &&
    Boolean(perpQuote && optionsQuote) &&
    perpQuote?.asset !== optionsQuote?.asset;
  const ready = accountReady(from) && accountReady(to);
  const blocked =
    from === to || !accountPresent(from) || !accountPresent(to) || assetMismatch;

  // Every contract target in an options cell shares one ledger account. Show
  // a picker only when several underlyings (separate ledgers) are configured.
  const optionsAccounts = useMemo(() => {
    const byUnderlying = new Map<string, (typeof wallet.optionsTargets)[number]>();
    for (const target of wallet.optionsTargets) {
      const key = target.options_underlying || target.id;
      if (!byUnderlying.has(key)) byUnderlying.set(key, target);
    }
    return [...byUnderlying.values()];
  }, [wallet.optionsTargets]);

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

  const accountRows = useMemo(() => {
    const rows: {
      account: "Spot" | "Perpetual" | "Options";
      asset: string;
      free: string;
      locked: string;
    }[] = [];
    for (const balance of wallet.spotBalances) {
      rows.push({
        account: "Spot",
        asset: balance.asset,
        free: balance.free,
        locked: balance.locked,
      });
    }
    for (const balance of wallet.perpAssets?.balances ?? []) {
      rows.push({
        account: "Perpetual",
        asset: balance.asset,
        free: balance.free,
        locked: balance.locked,
      });
    }
    for (const balance of wallet.optionsAssets?.balances ?? []) {
      rows.push({
        account: "Options",
        asset: balance.asset,
        free: balance.free,
        locked: balance.locked,
      });
    }
    return rows;
  }, [wallet.spotBalances, wallet.perpAssets, wallet.optionsAssets]);

  const swap = () => {
    setFrom(to);
    setTo(from);
  };

  const submit = async () => {
    const value = amount.trim();
    if (!value || !(Number(value) > 0)) {
      setNotice({ tone: "warn", text: "Enter a positive amount." });
      return;
    }
    if (Number.isFinite(sourceFree) && Number(value) > sourceFree) {
      setNotice({
        tone: "bad",
        text: `Amount exceeds the available ${sourceBalance?.asset ?? moveAsset} balance.`,
      });
      return;
    }
    if (blocked) {
      setNotice({ tone: "warn", text: "Choose two available accounts with the same quote asset." });
      return;
    }
    setBusy(true);
    setNotice(null);
    try {
      const result = await wallet.transfer(from, to, value);
      const legs = result.legs?.length ?? 1;
      const tone =
        result.state === "failed" ? "bad" : result.state === "pending" ? "warn" : "good";
      setNotice({
        tone,
        text:
          result.message ||
          `${accountShort(from)} → ${accountShort(to)} ${result.state}; ${legs} leg${legs === 1 ? "" : "s"} submitted. The state updates below.`,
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
          <p>Spot, perpetual and options collateral with transfers across all three.</p>
        </div>
        <div className="wallet-updated muted small">
          <span>user {userId}</span>
          {wallet.updatedAt
            ? `updated ${new Date(wallet.updatedAt).toLocaleTimeString()}`
            : catalogError && !backends
              ? "order desk unavailable"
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
      {optionsAccounts.length > 1 ? (
        <div className="wallet-target-row">
          <span className="muted small">Options account</span>
          <select
            value={wallet.optionsTarget?.id ?? ""}
            onChange={(event) => wallet.setOptionsTarget(event.target.value)}
          >
            {optionsAccounts.map((target) => (
              <option key={target.id} value={target.id}>
                {target.options_underlying
                  ? `${target.options_underlying} · ${target.label ?? target.id}`
                  : target.label ?? target.id}
              </option>
            ))}
          </select>
        </div>
      ) : null}

      <div className="wallet-summary-grid">
        <section className="wallet-card">
          <div className="wallet-card-head">
            <h3>Spot account</h3>
            <span className="badge neutral">
              {wallet.spotBalances.length} asset{wallet.spotBalances.length === 1 ? "" : "s"}
            </span>
          </div>
          {wallet.spotBalances.length ? (
            wallet.spotBalances.map((balance) => (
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
            free · shared spot ledger
          </div>
        </section>

        <section className="wallet-card">
          <div className="wallet-card-head">
            <h3>Perp collateral</h3>
            <span className={`badge ${wallet.perpAssets?.ledger ? "good" : "warn"}`}>
              {wallet.perpAssets?.ledger ? "enforced" : "ledger off"}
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

        <section className="wallet-card">
          <div className="wallet-card-head">
            <h3>Options collateral</h3>
            <span className={`badge ${wallet.optionsAssets?.ledger ? "good" : "warn"}`}>
              {wallet.optionsAssets?.ledger ? "enforced" : "ledger off"}
            </span>
          </div>
          {wallet.optionsAssets?.balances.length ? (
            wallet.optionsAssets.balances.map((balance) => (
              <div className="wallet-balance-row" key={balance.asset}>
                <span className="wallet-asset">{balance.asset}</span>
                <span className="mono" title={formatAmount(balance.free)}>
                  {formatAmountCompact(balance.free)}
                </span>
              </div>
            ))
          ) : (
            <div className="empty small">No options collateral for this user.</div>
          )}
          <div className="wallet-card-foot muted small">
            {wallet.optionsTarget
              ? `${wallet.optionsTarget.options_underlying ?? wallet.optionsTarget.id} · premiums and stress margin`
              : "configure an options target"}
          </div>
        </section>
      </div>

      <RiskPanel state={wallet.perpState} quote={perpAsset} />

      <section className="panel wallet-transfer-panel">
        <div className="panel-head">
          <h2>Fund transfer</h2>
          <span className="muted small">
            spot · perp · options{crossDerivative ? " · routed through spot" : ""}
          </span>
        </div>
        <div className="wallet-transfer-body">
          <div className="wallet-transfer-columns">
            <div className="wallet-transfer-side">
              <span className="muted small">From</span>
              <select
                value={from}
                aria-label="Transfer source account"
                onChange={(event) =>
                  setFrom(event.target.value as DeskTransferAccount)
                }
              >
                {ACCOUNTS.filter(accountPresent).map((account) => (
                  <option key={account} value={account}>
                    {accountTitle(account)}
                  </option>
                ))}
              </select>
              <span className="mono small">
                {formatAmountCompact(sourceBalance?.free ?? "0")} {sourceAsset} free
              </span>
            </div>
            <button
              type="button"
              className="wallet-transfer-arrow wallet-swap"
              title="Swap source and destination"
              onClick={swap}
            >
              ⇄
            </button>
            <div className="wallet-transfer-side">
              <span className="muted small">To</span>
              <select
                value={to}
                aria-label="Transfer destination account"
                onChange={(event) => setTo(event.target.value as DeskTransferAccount)}
              >
                {ACCOUNTS.filter(accountPresent).map((account) => (
                  <option key={account} value={account}>
                    {accountTitle(account)}
                  </option>
                ))}
              </select>
              <span className="mono small">
                {formatAmountCompact(destinationBalance?.free ?? "0")} {destinationAsset} free
              </span>
            </div>
          </div>

          <label className="wallet-amount">
            <span className="muted small">Amount</span>
            <div>
              <input
                value={amount}
                inputMode="decimal"
                placeholder={`${moveAsset} amount`}
                disabled={!ready || blocked || busy}
                onChange={(event) => setAmount(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter") void submit();
                }}
              />
              <span className="muted small">{moveAsset}</span>
              <button
                type="button"
                className="ghost"
                disabled={!ready || blocked || busy || !(sourceFree > 0)}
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
              disabled={!ready || blocked || busy}
              onClick={() => void submit()}
            >
              {busy
                ? "Submitting…"
                : `Transfer to ${accountShort(to)}`}
            </button>
            <span className="muted small">
              No fee · the bridge worker applies each leg asynchronously
            </span>
          </div>

          {notice ? (
            <div className={`wallet-notice ${notice.tone}`}>{notice.text}</div>
          ) : null}
          {assetMismatch ? (
            <div className="wallet-notice warn">
              Perp collateral is {perpAsset} but options collateral is{" "}
              {optionsAsset}; a direct transfer cannot change assets. Transfer
              through spot or convert first.
            </div>
          ) : crossDerivative ? (
            <div className="wallet-notice">
              Perp ↔ Options is two legs through spot: the source leg settles
              before the destination leg is created.
            </div>
          ) : null}
          {!ready ? (
            <div className="wallet-notice warn">
              Ledger enforcement is off for one of the selected accounts;
              transfers are disabled.
            </div>
          ) : null}
        </div>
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
                  {value === "all"
                    ? "All"
                    : value === "deposit"
                      ? "In"
                      : "Out"}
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
                  <th>Route</th>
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
                          {routeLabel(entry)}
                        </span>
                      </td>
                      <td className="num mono" title={formatAmount(entry.amount)}>
                        {formatAmountCompact(entry.amount)}{" "}
                        {entry.account === "options" ? optionsAsset : perpAsset}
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
                          {formatSymbolQuantity(entry.position.size.replace(/^-/, ""), positionDisplay)}
                        </td>
                        <td className="num mono" title={formatAmount(entry.position.entry_price)}>
                          {formatSymbolPrice(entry.position.entry_price, positionDisplay)}
                        </td>
                        <td className="num mono" title={entry.mark?.mark ? formatAmount(entry.mark.mark) : undefined}>
                          {entry.mark?.mark ? formatSymbolPrice(entry.mark.mark, positionDisplay) : "—"}
                        </td>
                        <td className="num mono" title={formatAmount(entry.position.margin)}>
                          {formatSymbolQuote(entry.position.margin, positionDisplay)}
                        </td>
                        <td className="num mono" title={formatAmount(entry.position.liquidation_price)}>
                          {formatSymbolPrice(entry.position.liquidation_price, positionDisplay)}
                        </td>
                        <td className={`num mono ${upnl === null ? "" : signClass(upnl)}`}>
                          {upnl === null ? "—" : formatSymbolQuote(String(upnl), positionDisplay)}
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
                            {" "}· {row.account === "Spot" ? "cash" : "collateral"}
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
