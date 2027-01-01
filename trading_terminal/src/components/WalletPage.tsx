// Full wallet page: spot, perpetual and options accounts, the unified
// collateral-transfer form and durable transfer history. All amounts are
// exact ledger decimal strings; only validation and the position uPnL
// estimate use Number.

import { useEffect, useMemo, useRef, useState } from "react";
import { useWallet } from "../hooks/useWallet";
import { useMarketFeed } from "../hooks/useMarketFeed";
import type {
  DeskAssets,
  DeskBackends,
  DeskBalance,
  DeskPerpState,
  DeskTransferAccount,
  DeskWalletTransfer,
} from "../lib/types";
import { addAmounts, formatAmount, formatAmountCompact } from "../lib/format";
import { humanizeDeskError } from "../lib/deskErrors";
import {
  parseStoredChoice,
  readStorage,
  WALLET_DIRECTION_KEY,
  WALLET_FROM_KEY,
  WALLET_HIDE_ZERO_KEY,
  WALLET_ROUTE_KEY,
  WALLET_TO_KEY,
  writeStorage,
} from "../lib/persistence";
import { copyText } from "../lib/clipboard";
import {
  deliveryPositionUnrealizedPnl,
  positionUnrealizedPnl,
  visibleBalances,
  walletProductTitle,
} from "../lib/walletView";
import { formatLocalDateTime, formatLocalTime } from "../lib/time";
import { csvCell, downloadCsv } from "../lib/deskHistory";
import {
  filterTransferHistory,
  floorMaxAmount,
  friendlyTransferError,
  legStateLabel,
  transferRouteAccounts,
  transferStateTone,
  validateTransferAmount,
} from "../lib/transfers";
import type { MarkPriceFrame } from "../lib/types";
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
  activeState?: DeskPerpState | null;
}

type DirectionFilter = "all" | "deposit" | "withdraw";

const ACCOUNTS: DeskTransferAccount[] = ["spot", "perp", "delivery", "options"];

function accountShort(account: DeskTransferAccount): string {
  if (account === "perp") return "Perp";
  if (account === "delivery") return "Delivery";
  if (account === "options") return "Options";
  return "Spot";
}

function accountTitle(account: DeskTransferAccount): string {
  if (account === "perp") return "Perpetual collateral";
  if (account === "delivery") return "Delivery collateral";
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

function WalletBalanceTable({
  balances,
  empty,
  label,
}: {
  balances: DeskBalance[];
  empty: string;
  label: string;
}) {
  if (balances.length === 0) {
    return <div className="empty small">{empty}</div>;
  }
  return (
    <table className="wallet-mini-table" aria-label={label}>
      <thead>
        <tr>
          <th>Asset</th>
          <th className="num">Available</th>
          <th className="num">Locked</th>
        </tr>
      </thead>
      <tbody>
        {balances.map((balance) => (
          <tr key={balance.asset}>
            <td className="wallet-asset">{balance.asset}</td>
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
  );
}

function timeOf(ms: number): string {
  return formatLocalDateTime(ms);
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

function RiskPanel({
  state,
  quote,
  markPrice,
}: {
  state: DeskPerpState | null;
  quote: string;
  markPrice: MarkPriceFrame | null;
}) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const risk = state?.risk ?? null;
  const funding = risk?.funding ?? null;
  const insurance = risk?.insurance ?? null;
  const positionRisk = state?.account_risk ?? null;
  const mark = Number(markPrice?.p ?? risk?.mark?.mark ?? 0);
  const openInterest = Number(risk?.open_interest ?? 0);
  const openInterestUsdt = mark > 0 ? openInterest * mark : null;
  const rate =
    markPrice?.r === undefined || markPrice?.r === null || markPrice.r === ""
      ? Number.NaN
      : Number(markPrice.r);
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
          <span>Mark price</span>
          <strong className="mono">
            {mark > 0 ? `${formatAmountCompact(String(mark), 2)} ${quote}` : "—"}
          </strong>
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
  activeState = null,
}: Props) {
  const wallet = useWallet(backends, userId, activeTarget, activeAssets, activeState);
  const { symbols, subscribeFeed, markPrice: activeMark } = useMarketFeed();
  const [walletMark, setWalletMark] = useState<MarkPriceFrame | null>(null);
  const [from, setFrom] = useState<DeskTransferAccount>("spot");
  const [to, setTo] = useState<DeskTransferAccount>("perp");
  const [amount, setAmount] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<{ tone: string; text: string } | null>(null);
  const [lastTransfer, setLastTransfer] = useState<{
    id: string;
    state: string;
    reason?: string;
  } | null>(null);
  const [filter, setFilter] = useState<DirectionFilter>(() =>
    parseStoredChoice(
      readStorage(WALLET_DIRECTION_KEY),
      ["all", "deposit", "withdraw"] as const,
      "all",
    ),
  );
  const [routeFilter, setRouteFilter] = useState<"all" | DeskTransferAccount>(() =>
    parseStoredChoice(
      readStorage(WALLET_ROUTE_KEY),
      ["all", "spot", "perp", "delivery", "options"] as const,
      "all",
    ),
  );
  const [historyPage, setHistoryPage] = useState(1);
  const [fromDate, setFromDate] = useState(() => readStorage(WALLET_FROM_KEY) ?? "");
  const [toDate, setToDate] = useState(() => readStorage(WALLET_TO_KEY) ?? "");
  const [hideZero, setHideZero] = useState(() => readStorage(WALLET_HIDE_ZERO_KEY) === "1");
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const transferPanelRef = useRef<HTMLElement | null>(null);
  useEffect(() => {
    writeStorage(WALLET_DIRECTION_KEY, filter);
  }, [filter]);
  useEffect(() => {
    writeStorage(WALLET_ROUTE_KEY, routeFilter);
  }, [routeFilter]);
  useEffect(() => {
    writeStorage(WALLET_FROM_KEY, fromDate);
  }, [fromDate]);
  useEffect(() => {
    writeStorage(WALLET_TO_KEY, toDate);
  }, [toDate]);
  useEffect(() => {
    writeStorage(WALLET_HIDE_ZERO_KEY, hideZero ? "1" : "0");
  }, [hideZero]);

  const copyId = async (id: string) => {
    const copied = await copyText(id);
    if (!copied) return;
    setCopiedId(id);
    window.setTimeout(
      () => setCopiedId((current) => (current === id ? null : current)),
      1500,
    );
  };

  const spotBalancesView = visibleBalances(wallet.spotBalances, hideZero);
  const perpBalancesView = visibleBalances(wallet.perpAssets?.balances ?? [], hideZero);
  const deliveryBalancesView = visibleBalances(
    wallet.deliveryAssets?.balances ?? [],
    hideZero,
  );
  const optionsBalancesView = visibleBalances(
    wallet.optionsAssets?.balances ?? [],
    hideZero,
  );

  // Wallet keeps the perp mark/funding live even when the active desk market
  // is a different symbol (TERM-204).
  const perpFeedSymbol =
    wallet.perpTarget?.market_data_symbol ?? wallet.perpTarget?.id ?? "";
  useEffect(() => {
    if (!perpFeedSymbol) {
      setWalletMark(null);
      return;
    }
    return subscribeFeed(perpFeedSymbol, ["markPrice@1s"], (data) => {
      if (data.e !== "markPriceUpdate") return;
      setWalletMark(data as unknown as MarkPriceFrame);
    });
  }, [perpFeedSymbol, subscribeFeed]);

  const perpQuote = wallet.perpAssets?.balances[0] ?? null;
  const deliveryQuote = wallet.deliveryAssets?.balances[0] ?? null;
  const optionsQuote = wallet.optionsAssets?.balances[0] ?? null;
  const perpAsset = perpQuote?.asset ?? "USDT";
  const optionsAsset = optionsQuote?.asset ?? "USD";
  const deliverySymbolInfo = symbols.find(
    (entry) =>
      entry.targetId === wallet.deliveryTarget?.id ||
      entry.symbol === activeTarget,
  );
  const deliveryAsset =
    deliveryQuote?.asset ??
    deliverySymbolInfo?.base_asset ??
    wallet.deliveryTarget?.label?.split("/")[0]?.trim().split(/\s+/)[0] ??
    "base";
  const perpSymbolId = activeTarget ?? wallet.perpTarget?.id ?? null;
  const positionDisplay = useMemo(
    () => displayForInfo(symbols.find((entry) => entry.symbol === perpSymbolId)),
    [symbols, perpSymbolId],
  );
  const deliveryDisplay = displayForInfo(deliverySymbolInfo);

  // Clear stale notices and history paging whenever the route or user changes
  // (TERM-205). The form keeps its amount only when the route stays valid.
  useEffect(() => {
    setNotice(null);
    setLastTransfer(null);
    setHistoryPage(1);
  }, [from, to, userId]);

  // Fall back to the configured derivative account when the default target
  // is absent.
  useEffect(() => {
    if (to === "perp" && !wallet.perpTarget) {
      if (wallet.deliveryTarget) setTo("delivery");
      else if (wallet.optionsTarget) setTo("options");
    }
    if (to === "delivery" && !wallet.deliveryTarget && wallet.perpTarget) {
      setTo("perp");
    }
    if (to === "options" && !wallet.optionsTarget) {
      if (wallet.perpTarget) setTo("perp");
      else if (wallet.deliveryTarget) setTo("delivery");
    }
  }, [
    to,
    wallet.deliveryTarget,
    wallet.optionsTarget,
    wallet.perpTarget,
  ]);

  const accountPresent = (account: DeskTransferAccount): boolean => {
    if (account === "spot") return Boolean(wallet.spotTarget);
    if (account === "perp") return Boolean(wallet.perpTarget);
    if (account === "delivery") return Boolean(wallet.deliveryTarget);
    return Boolean(wallet.optionsTarget);
  };
  const accountReady = (account: DeskTransferAccount): boolean => {
    if (account === "spot") return wallet.spotAssets?.ledger === true;
    if (account === "perp") return wallet.perpAssets?.ledger === true;
    if (account === "delivery") return wallet.deliveryAssets?.ledger === true;
    return wallet.optionsAssets?.ledger === true;
  };
  const nextDerivative =
    ACCOUNTS.find(
      (account) => account !== "spot" && accountPresent(account),
    ) ?? null;
  const startTransfer = (
    fromAccount: DeskTransferAccount,
    toAccount: DeskTransferAccount,
  ) => {
    if (
      fromAccount === toAccount ||
      !accountPresent(fromAccount) ||
      !accountPresent(toAccount)
    ) {
      return;
    }
    setFrom(fromAccount);
    setTo(toAccount);
    requestAnimationFrame(() =>
      transferPanelRef.current?.scrollIntoView({
        behavior: "smooth",
        block: "start",
      }),
    );
  };

  const derivativeAsset = (account: DeskTransferAccount): string | null => {
    if (account === "perp") return perpQuote?.asset ?? null;
    if (account === "delivery") return deliveryQuote?.asset ?? null;
    if (account === "options") return optionsQuote?.asset ?? null;
    return null;
  };
  const derivativeBalance = (account: DeskTransferAccount) => {
    if (account === "perp") return perpQuote;
    if (account === "delivery") return deliveryQuote;
    if (account === "options") return optionsQuote;
    return null;
  };
  const derivativeAssetLabel = (account: DeskTransferAccount): string | null => {
    if (account === "perp") return perpAsset;
    if (account === "delivery") return deliveryAsset;
    if (account === "options") return optionsAsset;
    return null;
  };
  // The asset follows the derivative account. Spot is the source/destination
  // for that same asset (USDT for perp, BTC/ETH collateral for delivery, USD
  // for options).
  const moveAsset =
    from === "spot"
      ? derivativeAsset(to) ?? optionsAsset
      : derivativeAsset(from) ?? perpAsset;
  const sourceBalance =
    from === "spot"
      ? wallet.spotBalances.find((balance) => balance.asset === moveAsset) ?? null
      : derivativeBalance(from);
  const destinationBalance =
    to === "spot"
      ? wallet.spotBalances.find((balance) => balance.asset === moveAsset) ?? null
      : derivativeBalance(to);
  // Each side keeps its own asset label. They match for a valid route; a
  // perp<->options mismatch shows USDT vs USD instead of mislabeling one side.
  const sourceAsset =
    from === "spot" ? moveAsset : derivativeAssetLabel(from) ?? moveAsset;
  const destinationAsset =
    to === "spot" ? moveAsset : derivativeAssetLabel(to) ?? moveAsset;
  const maxAmount = sourceBalance?.free ?? "0";

  const crossDerivative =
    from !== "spot" && to !== "spot" && from !== to;
  const unsupportedDeliveryCross =
    crossDerivative && (from === "delivery" || to === "delivery");
  const fromDerivativeAsset = derivativeAsset(from);
  const toDerivativeAsset = derivativeAsset(to);
  const assetMismatch =
    crossDerivative &&
    !unsupportedDeliveryCross &&
    fromDerivativeAsset !== null &&
    toDerivativeAsset !== null &&
    fromDerivativeAsset !== toDerivativeAsset;
  const ready = accountReady(from) && accountReady(to);
  const blocked =
    from === to ||
    !accountPresent(from) ||
    !accountPresent(to) ||
    assetMismatch ||
    unsupportedDeliveryCross;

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
      filterTransferHistory(wallet.transfers, {
        direction: filter,
        route: routeFilter,
        fromMs: fromDate ? Date.parse(fromDate) : null,
        toMs: toDate ? Date.parse(toDate) : null,
        page: historyPage,
        pageSize: 10,
      }),
    [filter, routeFilter, fromDate, toDate, historyPage, wallet.transfers],
  );

  const assetForTransfer = (entry: DeskWalletTransfer): string => {
    const accounts = transferRouteAccounts(entry);
    if (
      accounts.from === "delivery" ||
      accounts.to === "delivery" ||
      entry.account === "delivery"
    ) {
      return deliveryAsset;
    }
    if (
      accounts.from === "options" ||
      accounts.to === "options" ||
      entry.account === "options"
    ) {
      return optionsAsset;
    }
    return perpAsset;
  };

  const exportTransfers = () => {
    const all = filterTransferHistory(wallet.transfers, {
      direction: filter,
      route: routeFilter,
      fromMs: fromDate ? Date.parse(fromDate) : null,
      toMs: toDate ? Date.parse(toDate) : null,
      page: 1,
      pageSize: 100_000,
    }).rows;
    const lines = [
      ["time", "transferId", "route", "amount", "asset", "state", "reason", "updated"],
      ...all.map((entry) => {
        const accounts = transferRouteAccounts(entry);
        return [
          formatLocalDateTime(entry.created_ms),
          entry.transfer_id,
          `${accounts.from}->${accounts.to}`,
          entry.amount,
          assetForTransfer(entry),
          legStateLabel(entry.state),
          entry.reason ?? "",
          formatLocalDateTime(entry.updated_ms),
        ];
      }),
    ];
    downloadCsv(
      `wallet-transfers-${userId}.csv`,
      lines.map((row) => row.map(csvCell).join(",")).join("\n"),
    );
  };

  // Follow the inline transfer status as the history entry advances through
  // pending/complete/failed and surface its final reason.
  useEffect(() => {
    if (!lastTransfer) return;
    const entry = wallet.transfers.find((row) => row.transfer_id === lastTransfer.id);
    if (!entry) return;
    if (entry.state !== lastTransfer.state || entry.reason !== lastTransfer.reason) {
      setLastTransfer({ id: entry.transfer_id, state: entry.state, reason: entry.reason });
    }
  }, [wallet.transfers, lastTransfer]);

  // Update the top transfer notice when the tracked bridge leg reaches a
  // terminal state, so a submitted "Pending" banner never lingers after the
  // history row and account cards have already completed.
  const lastTransferNoticeKey = useRef<string | null>(null);
  useEffect(() => {
    if (!lastTransfer) {
      lastTransferNoticeKey.current = null;
      return;
    }
    const key = `${lastTransfer.id}:${lastTransfer.state}:${lastTransfer.reason ?? ""}`;
    const previous = lastTransferNoticeKey.current;
    lastTransferNoticeKey.current = key;
    if (previous === null || previous === key) return;
    if (!previous.startsWith(`${lastTransfer.id}:`)) return;
    const label = legStateLabel(lastTransfer.state);
    setNotice({
      tone: label === "Completed" ? "good" : label === "Failed" ? "bad" : "warn",
      text: `Transfer ${shortId(lastTransfer.id)} ${label.toLowerCase()}${
        lastTransfer.reason ? ` · ${humanizeDeskError(lastTransfer.reason)}` : ""
      }.`,
    });
  }, [lastTransfer]);

  const assetDecimals = useMemo(() => {
    if (moveAsset === perpAsset) return wallet.perpTarget?.quote_decimals ?? 2;
    if (moveAsset === deliveryAsset) return 8;
    if (moveAsset === optionsAsset) return wallet.optionsTarget?.quote_decimals ?? 2;
    if (wallet.spotTarget) {
      const quoteCode = wallet.spotTarget.label?.split("/")[1]?.trim().split(/\s+/)[0];
      if (quoteCode === moveAsset) return wallet.spotTarget.quote_decimals ?? 2;
    }
    return 2;
  }, [
    moveAsset,
    perpAsset,
    deliveryAsset,
    optionsAsset,
    wallet.perpTarget,
    wallet.optionsTarget,
    wallet.spotTarget,
  ]);
  const flooredMax = floorMaxAmount(maxAmount, assetDecimals);
  const openPositions = wallet.positions.filter(
    (entry) => Number(entry.position.size) !== 0,
  );
  const openDeliveryPositions = (wallet.deliveryState?.positions ?? []).filter(
    (entry) => Number(entry.position.size) !== 0,
  );
  const perpCollateralTotal = perpQuote
    ? addAmounts(perpQuote.free, perpQuote.locked)
    : "0";
  const deliveryCollateralTotal = deliveryQuote
    ? addAmounts(deliveryQuote.free, deliveryQuote.locked)
    : "0";
  const optionsCollateralTotal = optionsQuote
    ? addAmounts(optionsQuote.free, optionsQuote.locked)
    : "0";
  const perpMarginUsed = openPositions.reduce(
    (sum, entry) => sum + (Number(entry.position.margin) || 0),
    0,
  );
  const perpUpnlValues = openPositions
    .map((entry) => positionUnrealizedPnl(entry))
    .filter((value): value is number => value !== null);
  const perpUpnl =
    perpUpnlValues.length > 0
      ? perpUpnlValues.reduce((sum, value) => sum + value, 0)
      : null;
  const deliveryMarginUsed = openDeliveryPositions.reduce(
    (sum, entry) => sum + (Number(entry.position.margin) || 0),
    0,
  );
  const deliveryUpnlValues = openDeliveryPositions
    .map((entry) =>
      deliveryPositionUnrealizedPnl(
        entry,
        wallet.deliveryTarget?.delivery_multiplier,
      ),
    )
    .filter((value): value is number => value !== null);
  const deliveryRiskUpnl = Number(
    wallet.deliveryState?.account_risk?.unrealized_pnl,
  );
  const deliveryUpnl =
    deliveryUpnlValues.length > 0
      ? deliveryUpnlValues.reduce((sum, value) => sum + value, 0)
      : openDeliveryPositions.length > 0 && Number.isFinite(deliveryRiskUpnl)
        ? deliveryRiskUpnl
        : null;
  const displayUpnl = (
    value: number | null,
    asset: string,
    decimals = 6,
  ): string =>
    value === null
      ? "—"
      : `${value >= 0 ? "+" : ""}${formatAmountCompact(value.toFixed(decimals))} ${asset}`;

  const accountRows = useMemo(() => {
    const rows: {
      account: "Spot" | "Perpetual" | "Delivery" | "Options";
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
    for (const balance of wallet.deliveryAssets?.balances ?? []) {
      rows.push({
        account: "Delivery",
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
  }, [
    wallet.spotBalances,
    wallet.perpAssets,
    wallet.deliveryAssets,
    wallet.optionsAssets,
  ]);

  const swap = () => {
    setFrom(to);
    setTo(from);
  };

  const submit = async () => {
    const validation = validateTransferAmount(
      amount,
      sourceBalance?.free ?? "0",
      sourceAsset,
      assetDecimals,
    );
    if (!validation.valid || !validation.normalized) {
      setNotice({ tone: "warn", text: validation.error ?? "Enter a valid amount." });
      return;
    }
    if (blocked) {
      setNotice({
        tone: "warn",
        text: unsupportedDeliveryCross
          ? "Delivery transfers route through spot; transfer to spot first."
          : assetMismatch
            ? `Perp collateral is ${perpAsset} and options collateral is ${optionsAsset}; transfer through spot or convert first.`
            : "Choose two available accounts with the same quote asset.",
      });
      return;
    }
    setBusy(true);
    setNotice(null);
    setLastTransfer(null);
    try {
      const result = await wallet.transfer(from, to, validation.normalized);
      setLastTransfer({
        id: result.transfer_id,
        state: result.state,
        reason: result.message,
      });
      const tone =
        result.state === "failed" ? "bad" : result.state === "pending" ? "warn" : "good";
      setNotice({
        tone,
        text:
          (result.message ? humanizeDeskError(result.message) : "") ||
          `${accountShort(from)} → ${accountShort(to)} ${legStateLabel(result.state)}. The state updates below.`,
      });
      setAmount("");
    } catch (error) {
      setNotice({ tone: "bad", text: friendlyTransferError(error) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <main className="wallet-page" id="terminal-main">
      <div className="wallet-page-head">
        <div>
          <h1>General wallet</h1>
          <p>All spot, perpetual, delivery and options accounts with transfers and history.</p>
        </div>
        <div className="wallet-updated muted small">
          <span>user {userId}</span>
          {wallet.updatedAt
            ? `updated ${formatLocalTime(wallet.updatedAt)}`
            : catalogError && !backends
              ? "order desk unavailable"
              : wallet.loading
                ? "loading…"
                : "not updated"}
          <label className="wallet-hide-zero">
            <input
              type="checkbox"
              checked={hideZero}
              onChange={(event) => setHideZero(event.target.checked)}
            />
            Hide zero balances
          </label>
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

      {wallet.error ? (
        <div className="wallet-error" role="alert">{humanizeDeskError(wallet.error)}</div>
      ) : null}
      {wallet.perpTargets.length > 1 ? (
        <div className="wallet-target-row">
          <span className="muted small">Perpetual account</span>
          <select
            aria-label="Perpetual account"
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
      {wallet.deliveryTargets.length > 1 ? (
        <div className="wallet-target-row">
          <span className="muted small">Delivery account</span>
          <select
            aria-label="Delivery account"
            value={wallet.deliveryTarget?.id ?? ""}
            onChange={(event) => wallet.setDeliveryTarget(event.target.value)}
          >
            {wallet.deliveryTargets.map((target) => (
              <option key={target.id} value={target.id}>
                {target.delivery_display_alias
                  ? `${target.delivery_display_alias} · ${target.label ?? target.id}`
                  : target.label ?? target.id}
              </option>
            ))}
          </select>
        </div>
      ) : null}
      {optionsAccounts.length > 1 ? (
        <div className="wallet-target-row">
          <span className="muted small">Options account</span>
          <select
            aria-label="Options account"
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

      <div className="wallet-product-grid">
        <section
          className="wallet-card wallet-product-card spot-wallet"
          aria-label={walletProductTitle("spot")}
        >
          <div className="wallet-card-head">
            <div className="wallet-product-title">
              <h3>{walletProductTitle("spot")}</h3>
              <span className="muted small">Cash and trading balances</span>
            </div>
            <span className={`badge ${wallet.spotAssets?.ledger ? "good" : "warn"}`}>
              {wallet.spotAssets?.ledger ? "active" : "unavailable"}
            </span>
          </div>
          <WalletBalanceTable
            balances={spotBalancesView}
            empty={
              hideZero && wallet.spotBalances.length > 0
                ? "All spot balances are zero."
                : "No spot balance view."
            }
            label="Spot wallet balances"
          />
          <div className="wallet-product-foot">
            <span className="muted small">
              {spotBalancesView.length} asset
              {spotBalancesView.length === 1 ? "" : "s"} · spot ledger
            </span>
            {nextDerivative ? (
              <button
                type="button"
                className="wallet-product-action"
                onClick={() => startTransfer("spot", nextDerivative)}
              >
                Transfer to {accountShort(nextDerivative)}
              </button>
            ) : null}
          </div>
        </section>

        <section
          className="wallet-card wallet-product-card perpetual-wallet"
          aria-label={walletProductTitle("perpetual")}
        >
          <div className="wallet-card-head">
            <div className="wallet-product-title">
              <h3>{walletProductTitle("perpetual")}</h3>
              <span className="muted small">Isolated collateral</span>
            </div>
            <span className={`badge ${wallet.perpAssets?.ledger ? "good" : "warn"}`}>
              {wallet.perpAssets?.ledger ? "active" : "unavailable"}
            </span>
          </div>
          <div className="wallet-product-stats" aria-label="Perpetual wallet summary">
            <div className="wallet-product-stat">
              <span>Wallet balance</span>
              <strong className="mono">
                {perpQuote
                  ? `${formatAmountCompact(perpCollateralTotal)} ${perpAsset}`
                  : "—"}
              </strong>
            </div>
            <div className="wallet-product-stat">
              <span>Available</span>
              <strong className="mono">
                {perpQuote ? `${formatAmountCompact(perpQuote.free)} ${perpAsset}` : "—"}
              </strong>
            </div>
            <div className="wallet-product-stat">
              <span>Margin used</span>
              <strong className="mono">
                {formatAmountCompact(perpMarginUsed.toFixed(6))} {perpAsset}
              </strong>
            </div>
            <div className="wallet-product-stat">
              <span>Unrealized PnL</span>
              <strong className={`mono ${perpUpnl === null ? "" : signClass(perpUpnl)}`}>
                {displayUpnl(perpUpnl, perpAsset)}
              </strong>
            </div>
          </div>
          <WalletBalanceTable
            balances={perpBalancesView}
            empty={
              hideZero && (wallet.perpAssets?.balances.length ?? 0) > 0
                ? "All perp collateral balances are zero."
                : "No perp collateral for this user."
            }
            label="Perpetual wallet balances"
          />
          <div className="wallet-product-foot">
            <span className="muted small">
              {openPositions.length} open position
              {openPositions.length === 1 ? "" : "s"}
            </span>
            {wallet.spotTarget && accountPresent("perp") ? (
              <button
                type="button"
                className="wallet-product-action"
                onClick={() => startTransfer("spot", "perp")}
              >
                Fund from Spot
              </button>
            ) : null}
          </div>
        </section>

        <section
          className="wallet-card wallet-product-card delivery-wallet"
          aria-label={walletProductTitle("delivery")}
        >
          <div className="wallet-card-head">
            <div className="wallet-product-title">
              <h3>{walletProductTitle("delivery")}</h3>
              <span className="muted small">Inverse base-coin collateral</span>
            </div>
            <span className={`badge ${wallet.deliveryAssets?.ledger ? "good" : "warn"}`}>
              {wallet.deliveryAssets?.ledger ? "active" : "unavailable"}
            </span>
          </div>
          <div className="wallet-product-stats" aria-label="Delivery wallet summary">
            <div className="wallet-product-stat">
              <span>Wallet balance</span>
              <strong className="mono">
                {deliveryQuote
                  ? `${formatAmountCompact(deliveryCollateralTotal)} ${deliveryAsset}`
                  : "—"}
              </strong>
            </div>
            <div className="wallet-product-stat">
              <span>Available</span>
              <strong className="mono">
                {deliveryQuote
                  ? `${formatAmountCompact(deliveryQuote.free)} ${deliveryAsset}`
                  : "—"}
              </strong>
            </div>
            <div className="wallet-product-stat">
              <span>Margin used</span>
              <strong className="mono">
                {formatAmountCompact(deliveryMarginUsed.toFixed(8))} {deliveryAsset}
              </strong>
            </div>
            <div className="wallet-product-stat">
              <span>Unrealized PnL</span>
              <strong className={`mono ${deliveryUpnl === null ? "" : signClass(deliveryUpnl)}`}>
                {displayUpnl(deliveryUpnl, deliveryAsset, 8)}
              </strong>
            </div>
          </div>
          <WalletBalanceTable
            balances={deliveryBalancesView}
            empty={
              hideZero && (wallet.deliveryAssets?.balances.length ?? 0) > 0
                ? "All delivery collateral balances are zero."
                : "No delivery collateral for this user."
            }
            label="Delivery wallet balances"
          />
          <div className="wallet-product-foot">
            <span className="muted small">
              {wallet.deliveryTarget
                ? `${openDeliveryPositions.length} open position${openDeliveryPositions.length === 1 ? "" : "s"} · ${
                    wallet.deliveryTarget.delivery_display_alias ??
                    wallet.deliveryTarget.label ??
                    wallet.deliveryTarget.id
                  }`
                : "configure a delivery target"}
            </span>
            {wallet.spotTarget && accountPresent("delivery") ? (
              <button
                type="button"
                className="wallet-product-action"
                onClick={() => startTransfer("spot", "delivery")}
              >
                Fund from Spot
              </button>
            ) : null}
          </div>
        </section>

        <section
          className="wallet-card wallet-product-card options-wallet"
          aria-label={walletProductTitle("options")}
        >
          <div className="wallet-card-head">
            <div className="wallet-product-title">
              <h3>{walletProductTitle("options")}</h3>
              <span className="muted small">Premiums and stress margin</span>
            </div>
            <span className={`badge ${wallet.optionsAssets?.ledger ? "good" : "warn"}`}>
              {wallet.optionsAssets?.ledger ? "active" : "unavailable"}
            </span>
          </div>
          <div className="wallet-product-stats" aria-label="Options wallet summary">
            <div className="wallet-product-stat">
              <span>Wallet balance</span>
              <strong className="mono">
                {optionsQuote
                  ? `${formatAmountCompact(optionsCollateralTotal)} ${optionsAsset}`
                  : "—"}
              </strong>
            </div>
            <div className="wallet-product-stat">
              <span>Available</span>
              <strong className="mono">
                {optionsQuote
                  ? `${formatAmountCompact(optionsQuote.free)} ${optionsAsset}`
                  : "—"}
              </strong>
            </div>
          </div>
          <WalletBalanceTable
            balances={optionsBalancesView}
            empty={
              hideZero && (wallet.optionsAssets?.balances.length ?? 0) > 0
                ? "All options collateral balances are zero."
                : "No options collateral for this user."
            }
            label="Options wallet balances"
          />
          <div className="wallet-product-foot">
            <span className="muted small">
              {wallet.optionsTarget
                ? `${wallet.optionsTarget.options_underlying ?? wallet.optionsTarget.id} · stress-margin collateral`
                : "configure an options target"}
            </span>
            {wallet.spotTarget && accountPresent("options") ? (
              <button
                type="button"
                className="wallet-product-action"
                onClick={() => startTransfer("spot", "options")}
              >
                Fund from Spot
              </button>
            ) : null}
          </div>
        </section>
      </div>

      <section className="wallet-section" aria-label="Perpetual risk and funding">
        <div className="wallet-section-head">
          <h2>Perpetual risk &amp; funding</h2>
          <span className="muted small">
            {wallet.perpTarget?.label ?? wallet.perpTarget?.id ?? "selected perp market"}
          </span>
        </div>
        <RiskPanel
          state={wallet.perpState}
          quote={perpAsset}
          markPrice={walletMark ?? activeMark}
        />
      </section>

      <section ref={transferPanelRef} className="panel wallet-transfer-panel" id="wallet-transfer">
        <div className="panel-head">
          <h2>Fund transfer</h2>
          <span className="muted small">
            spot · perp · delivery · options
            {crossDerivative && !assetMismatch && !unsupportedDeliveryCross
              ? " · routed through spot"
              : ""}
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
                {formatAmountCompact(sourceBalance?.free ?? "0", assetDecimals)} {sourceAsset} free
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
                {formatAmountCompact(destinationBalance?.free ?? "0", assetDecimals)}{" "}
                {destinationAsset} free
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
                disabled={!ready || blocked || busy || flooredMax === "0"}
                title={`Max ${flooredMax} ${sourceAsset}`}
                onClick={() => setAmount(flooredMax)}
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
            <div className={`wallet-notice ${notice.tone}`} role="status" aria-live="polite">
              {notice.text}
            </div>
          ) : null}
          {lastTransfer ? (
            <div
              className={`wallet-notice ${transferStateTone(lastTransfer.state) === "bad" ? "bad" : transferStateTone(lastTransfer.state) === "good" ? "good" : ""}`}
              role="status"
              aria-live="polite"
            >
              Transfer {shortId(lastTransfer.id)} · {legStateLabel(lastTransfer.state)}
              {lastTransfer.reason ? ` · ${humanizeDeskError(lastTransfer.reason)}` : ""}
            </div>
          ) : null}
          {unsupportedDeliveryCross ? (
            <div className="wallet-notice warn">
              Delivery transfers route through spot; a direct delivery ↔ perp or
              options route is not supported. Transfer to spot first.
            </div>
          ) : assetMismatch ? (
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

      <div className={`wallet-lower-grid${wallet.deliveryTarget ? "" : " no-delivery-positions"}`}>
        <section className="panel wallet-positions-panel wallet-perp-positions-panel">
          <div className="panel-head">
            <h2>Perp positions</h2>
            <span className="muted small">{openPositions.length} open</span>
          </div>
          <div className="wallet-history-scroll">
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
                    <td colSpan={7} className="empty small">No open positions.</td>
                  </tr>
                ) : (
                  openPositions.map((entry) => {
                    const size = Number(entry.position.size);
                    const upnl = positionUnrealizedPnl(entry);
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
          </div>
        </section>

        {wallet.deliveryTarget ? (
          <section className="panel wallet-positions-panel wallet-delivery-positions-panel">
            <div className="panel-head">
              <h2>Delivery positions</h2>
              <span className="muted small">
                {openDeliveryPositions.length} open
              </span>
            </div>
            <div className="wallet-history-scroll">
              <table className="wallet-table compact">
                <thead>
                  <tr>
                    <th>Side</th>
                    <th className="num">Contracts</th>
                    <th className="num">Entry</th>
                    <th className="num">Mark</th>
                    <th className="num">Margin</th>
                    <th className="num">Liq.</th>
                    <th className="num">uPnL</th>
                  </tr>
                </thead>
                <tbody>
                  {openDeliveryPositions.length === 0 ? (
                    <tr>
                      <td colSpan={7} className="empty small">
                        No open delivery positions.
                      </td>
                    </tr>
                  ) : (
                    openDeliveryPositions.map((entry) => {
                      const size = Number(entry.position.size);
                      const upnl = deliveryPositionUnrealizedPnl(
                        entry,
                        wallet.deliveryTarget?.delivery_multiplier,
                      );
                      return (
                        <tr key={`delivery-${entry.position.user}-${entry.position.instrument}`}>
                          <td className={size > 0 ? "buy" : "sell"}>
                            {size > 0 ? "Long" : "Short"}
                          </td>
                          <td
                            className="num mono"
                            title={formatAmount(entry.position.size)}
                          >
                            {formatSymbolQuantity(
                              entry.position.size.replace(/^-/, ""),
                              deliveryDisplay,
                            )}
                          </td>
                          <td
                            className="num mono"
                            title={formatAmount(entry.position.entry_price)}
                          >
                            {formatSymbolPrice(
                              entry.position.entry_price,
                              deliveryDisplay,
                            )}
                          </td>
                          <td
                            className="num mono"
                            title={
                              entry.mark?.mark
                                ? formatAmount(entry.mark.mark)
                                : undefined
                            }
                          >
                            {entry.mark?.mark
                              ? formatSymbolPrice(
                                  entry.mark.mark,
                                  deliveryDisplay,
                                )
                              : "—"}
                          </td>
                          <td
                            className="num mono"
                            title={formatAmount(entry.position.margin)}
                          >
                            {formatAmountCompact(entry.position.margin)}{" "}
                            {deliveryAsset}
                          </td>
                          <td
                            className="num mono"
                            title={formatAmount(
                              entry.position.liquidation_price,
                            )}
                          >
                            {formatSymbolPrice(
                              entry.position.liquidation_price,
                              deliveryDisplay,
                            )}
                          </td>
                          <td
                            className={`num mono ${upnl === null ? "" : signClass(upnl)}`}
                          >
                            {upnl === null
                              ? "—"
                              : `${upnl >= 0 ? "+" : ""}${formatAmountCompact(upnl.toFixed(8))} ${deliveryAsset}`}
                          </td>
                        </tr>
                      );
                    })
                  )}
                </tbody>
              </table>
            </div>
          </section>
        ) : null}

        <section className="panel wallet-history-panel">
          <div className="panel-head">
            <h2>Asset history</h2>
            <div className="wallet-filters" role="group" aria-label="Transfer filter">
              {(["all", "deposit", "withdraw"] as const).map((value) => (
                <button
                  key={value}
                  type="button"
                  className={filter === value ? "active" : ""}
                  onClick={() => {
                    setFilter(value);
                    setHistoryPage(1);
                  }}
                >
                  {value === "all"
                    ? "All"
                    : value === "deposit"
                      ? "In"
                      : "Out"}
                </button>
              ))}
              <select
                aria-label="Transfer route filter"
                value={routeFilter}
                onChange={(event) => {
                  setRouteFilter(event.target.value as "all" | DeskTransferAccount);
                  setHistoryPage(1);
                }}
              >
                <option value="all">All accounts</option>
                <option value="spot">Spot</option>
                <option value="perp">Perp</option>
                <option value="delivery">Delivery</option>
                <option value="options">Options</option>
              </select>
              <input
                type="datetime-local"
                aria-label="Transfers from"
                value={fromDate}
                onChange={(event) => {
                  setFromDate(event.target.value);
                  setHistoryPage(1);
                }}
              />
              <input
                type="datetime-local"
                aria-label="Transfers to"
                value={toDate}
                onChange={(event) => {
                  setToDate(event.target.value);
                  setHistoryPage(1);
                }}
              />
              <button type="button" className="ghost" onClick={exportTransfers}>
                Export CSV
              </button>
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
                {filteredTransfers.rows.length === 0 ? (
                  <tr>
                    <td colSpan={7} className="empty small">
                      {wallet.transfers.length === 0
                        ? "No transfers yet."
                        : "No transfers match this filter."}
                    </td>
                  </tr>
                ) : (
                  filteredTransfers.rows.map((entry) => (
                    <tr key={entry.transfer_id}>
                      <td className="mono muted">{timeOf(entry.created_ms)}</td>
                      <td className="mono">
                        <span className="wallet-id-copy">
                          <button
                            type="button"
                            className="wallet-copy-button"
                            aria-label={`Copy transfer ID ${entry.transfer_id}`}
                            title={copiedId === entry.transfer_id ? "Copied" : "Copy transfer ID"}
                            onClick={() => void copyId(entry.transfer_id)}
                          >
                            {copiedId === entry.transfer_id ? "✓" : "⧉"}
                          </button>
                          <span title={entry.transfer_id}>{shortId(entry.transfer_id)}</span>
                        </span>
                      </td>
                      <td>
                        <span className={`wallet-direction-tag ${entry.direction}`}>
                          {routeLabel(entry)}
                        </span>
                      </td>
                      <td className="num mono" title={formatAmount(entry.amount)}>
                        {formatAmountCompact(entry.amount, assetDecimals)}{" "}
                        {assetForTransfer(entry)}
                      </td>
                      <td>
                        <span
                          className={`badge ${transferStateTone(entry.state)}`}
                          title={entry.state}
                        >
                          {legStateLabel(entry.state)}
                        </span>
                      </td>
                      <td className="mono muted">{timeOf(entry.updated_ms)}</td>
                      <td className="wallet-reason" title={entry.reason}>
                        {entry.reason ? humanizeDeskError(entry.reason) : "—"}
                      </td>
                    </tr>
                  ))
                )}
              </tbody>
            </table>
          </div>
          <div className="history-pager muted small">
            <button
              type="button"
              className="ghost"
              disabled={filteredTransfers.page <= 1}
              onClick={() => setHistoryPage((page) => Math.max(1, page - 1))}
            >
              Previous
            </button>
            <span>
              Page {filteredTransfers.page} / {filteredTransfers.pages} · {filteredTransfers.total}{" "}
              transfer{filteredTransfers.total === 1 ? "" : "s"}
            </span>
            <button
              type="button"
              className="ghost"
              disabled={filteredTransfers.page >= filteredTransfers.pages}
              onClick={() => setHistoryPage((page) => Math.min(filteredTransfers.pages, page + 1))}
            >
              Next
            </button>
          </div>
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
                {accountRows.length === 0 ? (
                  <tr>
                    <td colSpan={4} className="empty small">
                      {wallet.loading ? "Loading balances…" : "No balances for this user."}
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
      </div>
    </main>
  );
}
