// Options workspace: chain-first layout with the underlying/expiry strip,
// two-sided chain, margin ticket, payoff and the history/positions panel.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useOptionsAccount } from "../../hooks/useOptionsAccount";
import { useOptionsChain } from "../../hooks/useOptionsChain";
import {
  useOptionMarkMap,
  useOptionOpenInterestMap,
  useOptionUnderlyingMark,
} from "../../hooks/useOptionMark";
import { useOptionsMarket } from "../../hooks/useOptionsMarket";
import { useOptionsPortfolio } from "../../hooks/useOptionsPortfolio";
import { useOptionsPrivateStream } from "../../hooks/useOptionsPrivateStream";
import { useNotifications } from "../../hooks/useNotifications";
import { useLiveTab } from "../../hooks/useLiveTab";
import { useMediaQuery } from "../../hooks/useMediaQuery";
import { useUnderlyingSamples } from "../../hooks/useUnderlyingSamples";
import { getAssets } from "../../lib/desk";
import { moveTabFocus } from "../../lib/a11y";
import { humanizeDeskError } from "../../lib/deskErrors";
import {
  OPTIONS_GREEKS_PER_CONTRACT_KEY,
  OPTIONS_MAX_STRIKE_KEY,
  OPTIONS_MIN_STRIKE_KEY,
  OPTIONS_WINDOW_KEY,
  readStorage,
  writeStorage,
} from "../../lib/persistence";
import {
  canonicalStrike,
  readOptionFavorites,
  toggleFavoriteStrike,
  writeOptionFavorites,
  type OptionFavorites,
} from "../../lib/optionsFavorites";
import { optionSearchLabel, searchOptionRows } from "../../lib/optionsSearch";
import { normalizeNotificationSymbol } from "../../lib/notifications";
import {
  cancelOptionOrder,
  fetchOptionOrderHistoryPage,
  getOptionContracts,
  type OptionChainRow,
  type OptionOrderView,
  type OptionSide,
  type OptionStateView,
} from "../../lib/options";
import {
  OPTION_HISTORY_MAX_ROWS,
  OPTION_HISTORY_PAGE_LIMIT,
  boundOptionHistoryRecent,
  initialOptionHistoryViewState,
  mergeBoundedOptionHistory,
  mergeOptionHistoryPage,
  mergeOptionOrderHistory,
  nextOptionHistoryLimit,
  optionHistoryStatusText,
  optionHistoryTabCount,
  type OptionHistoryViewState,
} from "../../lib/optionsHistory";
import { ivLabel, orderStateLabel } from "../../lib/optionFormat";
import {
  deepLinkedOptionRow,
  firstPositivePrice,
  nearestOptionRow,
  optionCloseSeed,
  optionReduceOnlySeed,
  optionSeedPrice,
  optionSelectionBlocked,
  parseOptionDeepLink,
} from "../../lib/optionTicket";
import {
  defaultOptionExpiry,
  listedOptionTarget,
  riskPhaseAllowed,
} from "../../lib/optionLifecycle";
import {
  chainDegradedCopy,
  filterOptionChainStrikes,
  groupOptionChainStrikes,
} from "../../lib/optionsChain";
import {
  historicalOptionContract,
  historicalOptionContracts,
  lifecycleBlockingNotice,
  optionExpiryBadgeLabel,
  optionStatusAllowsNewRisk,
  optionStatusAllowsReduction,
  optionStatusLabel,
  resolveOptionLifecycle,
  resolvePositionOption,
  stricterOptionStatus,
  type OptionLifecycleStatus,
} from "../../lib/historicalOptions";
import { displayForOptionContract } from "../../lib/symbolFormat";
import type { DeskTarget } from "../../lib/types";
import { OrderBook } from "../OrderBook";
import { Trades } from "../Trades";
import { OptionsBottomTabs, type OptionsPositionRow } from "./OptionsBottomTabs";
import { OptionsChain } from "./OptionsChain";
import { OptionsChart } from "./OptionsChart";
import { OptionsHeader } from "./OptionsHeader";
import { OptionsStrategy } from "./OptionsStrategy";
import { OptionTicket, type TicketSeed } from "./OptionTicket";

interface Props {
  targets: DeskTarget[];
  ready: boolean;
  /** Set while the BFF target catalog cannot be read and no list is cached. */
  catalogError?: string | null;
  userId: number;
  debug?: boolean;
}

type Workspace = "chain" | "chart" | "strategy";

const WORKSPACES: Array<{ id: Workspace; label: string }> = [
  { id: "chain", label: "Chain" },
  { id: "chart", label: "Chart & book" },
  { id: "strategy", label: "Strategy & IV" },
];

function optionsOf(targets: DeskTarget[]): DeskTarget[] {
  return targets.filter((target) => target.product === "options");
}

function underlyingOf(target: DeskTarget): string {
  return target.options_underlying?.trim() || "OPTIONS";
}

function phaseLabel(phase: string): string {
  return phase.replaceAll("_", " ");
}

function normalizeOptionState(value: string): string {
  return value.replace(/[A-Z]/g, (letter) => `_${letter.toLowerCase()}`).replace(/^_/, "").toLowerCase();
}

function medianStrike(rows: OptionChainRow[]): number {
  const strikes = [...new Set(rows.map((row) => Number(row.strike)))]
    .filter((value) => Number.isFinite(value) && value > 0)
    .sort((a, b) => a - b);
  if (strikes.length === 0) return 0;
  return strikes[Math.floor(strikes.length / 2)];
}

function atmIv(rows: OptionChainRow[], expiry: number | "all", index: number): string | null {
  const scoped = expiry === "all" ? rows : rows.filter((row) => row.expiryTs === expiry);
  if (scoped.length === 0) return null;
  const target = index > 0 ? index : medianStrike(scoped);
  let strike: number | null = null;
  let distance = Number.POSITIVE_INFINITY;
  for (const row of scoped) {
    const next = Math.abs(Number(row.strike) - target);
    if (next < distance) {
      distance = next;
      strike = Number(row.strike);
    }
  }
  if (strike === null) return null;
  const ivs = scoped
    .filter((row) => Number(row.strike) === strike)
    .map((row) => Number(row.iv))
    .filter((value) => Number.isFinite(value) && value > 0);
  if (ivs.length === 0) return null;
  return String(ivs.reduce((sum, value) => sum + value, 0) / ivs.length);
}

export function OptionsPage({ targets, ready, catalogError = null, userId, debug = false }: Props) {
  const live = useLiveTab();
  const deepLink = useRef(parseOptionDeepLink(window.location.search)).current;
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const optionsTargets = useMemo(() => optionsOf(targets), [targets]);
  const listedOptionsTargets = useMemo(
    () => optionsTargets.filter((target) => listedOptionTarget(target, now)),
    [optionsTargets, now],
  );
  const underlyings = useMemo(
    () =>
      [
        ...new Set(
          (listedOptionsTargets.length > 0
            ? listedOptionsTargets
            : optionsTargets
          ).map(underlyingOf),
        ),
      ].sort(),
    [listedOptionsTargets, optionsTargets],
  );
  const [underlying, setUnderlying] = useState<string | null>(() => deepLink.underlying);
  const effectiveUnderlying =
    underlying && underlyings.includes(underlying) ? underlying : underlyings[0] ?? null;

  useEffect(() => {
    if (underlying === null && effectiveUnderlying) setUnderlying(effectiveUnderlying);
  }, [underlying, effectiveUnderlying]);

  // Keep the full target list for positions, orders and settlement labels;
  // only the live chain is restricted to listed (non-expired) contracts.
  const targetsForUnderlying = useMemo(
    () =>
      optionsTargets.filter(
        (target) => !effectiveUnderlying || underlyingOf(target) === effectiveUnderlying,
      ),
    [optionsTargets, effectiveUnderlying],
  );
  const activeTargetsForUnderlying = useMemo(
    () => targetsForUnderlying.filter((target) => listedOptionTarget(target, now)),
    [targetsForUnderlying, now],
  );
  const anySource = useMemo(
    () =>
      targetsForUnderlying.find((target) => target.options_pricer) ??
      targetsForUnderlying[0] ??
      null,
    [targetsForUnderlying],
  );
  const chainSource = useMemo(
    () =>
      activeTargetsForUnderlying.find((target) => target.options_pricer) ??
      activeTargetsForUnderlying[0] ??
      null,
    [activeTargetsForUnderlying],
  );
  const source = chainSource ?? anySource;

  const markMap = useOptionMarkMap(source);
  const chain = useOptionsChain(
    activeTargetsForUnderlying,
    chainSource,
    effectiveUnderlying,
    markMap,
  );
  const activeChainRows = useMemo(
    () => chain.rows.filter((row) => row.expiryTs > now),
    [chain.rows, now],
  );
  const optionRowLifecycle = useCallback(
    (row: OptionChainRow) => {
      const target = activeTargetsForUnderlying.find(
        (entry) => entry.options_contract === row.contract,
      );
      return resolveOptionLifecycle({
        phase: target?.phase,
        contractStatus: row.status ?? target?.status,
        tradingStatus: row.tradingStatus ?? target?.tradingStatus,
        expiryTs: row.expiryTs,
        lastTradeTs: row.lastTradeTs ?? target?.lastTradeTs ?? null,
        cutoffTime: row.cutoffTime ?? target?.cutoffTime ?? null,
        now,
      });
    },
    [activeTargetsForUnderlying, now],
  );
  const optionRowTradable = useCallback(
    (row: OptionChainRow) => optionStatusAllowsNewRisk(optionRowLifecycle(row)),
    [optionRowLifecycle],
  );
  const expiries = useMemo(
    () => [...new Set(activeChainRows.map((row) => row.expiryTs))].sort((a, b) => a - b),
    [activeChainRows],
  );
  const expiryStatuses = useMemo(() => {
    const statuses = new Map<
      number,
      { status: OptionLifecycleStatus; trading: boolean; label: string | null }
    >();
    for (const ts of expiries) {
      const rows = activeChainRows.filter((row) => row.expiryTs === ts);
      if (rows.length === 0) continue;
      const resolved = rows.map(optionRowLifecycle);
      const trading = resolved.some((status) => status === "trading");
      const status: OptionLifecycleStatus = trading
        ? "trading"
        : resolved.find((entry) => entry !== "trading") ?? "unknown";
      statuses.set(ts, {
        status,
        trading,
        label: trading ? null : optionExpiryBadgeLabel(status),
      });
    }
    return statuses;
  }, [expiries, activeChainRows, optionRowLifecycle]);
  const [expiry, setExpiry] = useState<number | "all" | null>(() => deepLink.expiry);
  const [contractSearch, setContractSearch] = useState("");
  const [favorites, setFavorites] = useState<OptionFavorites>(() => readOptionFavorites());
  const [favoritesOnly, setFavoritesOnly] = useState(false);
  useEffect(() => {
    writeOptionFavorites(favorites);
  }, [favorites]);
  const favoriteStrikes = useMemo(
    () =>
      new Set(
        favorites[(effectiveUnderlying ?? "").trim().toUpperCase()] ?? [],
      ),
    [favorites, effectiveUnderlying],
  );
  const toggleFavorite = useCallback(
    (strike: string) => {
      if (!effectiveUnderlying) return;
      setFavorites((current) =>
        toggleFavoriteStrike(current, effectiveUnderlying, strike),
      );
    },
    [effectiveUnderlying],
  );
  const searchResults = useMemo(
    () =>
      searchOptionRows(activeChainRows, contractSearch, "all", 12).map(
        (row) => ({ contract: row.contract, label: optionSearchLabel(row) }),
      ),
    [activeChainRows, contractSearch],
  );
  const tradingExpiries = useMemo(
    () => expiries.filter((ts) => expiryStatuses.get(ts)?.trading),
    [expiries, expiryStatuses],
  );
  const nearestExpiry = useMemo(
    () => defaultOptionExpiry(expiries, tradingExpiries, now),
    [expiries, tradingExpiries, now],
  );
  const activeExpiry: number | "all" = expiry ?? nearestExpiry ?? "all";
  // OI is sequenced per expiry; only subscribe the expiry that is displayed.
  const openInterestRows = useMemo(
    () =>
      activeExpiry === "all"
        ? activeChainRows
        : activeChainRows.filter((row) => row.expiryTs === activeExpiry),
    [activeChainRows, activeExpiry],
  );
  const openInterest = useOptionOpenInterestMap(
    source?.options_underlying ?? "",
    openInterestRows,
  );
  // The published market-data mark drives the header/chart; there is no BFF
  // mark poll fallback.
  const streamMark = useOptionUnderlyingMark(source);
  const liveMark = streamMark?.status === "connected" ? streamMark : null;
  const underlyingMarkNum = useMemo(() => {
    const value = Number(liveMark?.underlyingPrice ?? 0);
    return Number.isFinite(value) && value > 0 ? value : 0;
  }, [liveMark]);

  useEffect(() => {
    if (expiry === "all") return;
    if (expiries.length === 0) return;
    if (expiry !== null && expiries.includes(expiry)) return;
    setExpiry(nearestExpiry ?? "all");
  }, [expiry, expiries, nearestExpiry]);

  const [windowSize, setWindowSize] = useState(() => {
    const raw = readStorage(OPTIONS_WINDOW_KEY);
    const stored = raw === null ? Number.NaN : Number(raw);
    return Number.isFinite(stored) && stored >= 0 ? stored : 10;
  });
  useEffect(() => {
    writeStorage(OPTIONS_WINDOW_KEY, String(windowSize));
  }, [windowSize]);
  const [minStrike, setMinStrike] = useState(
    () => readStorage(OPTIONS_MIN_STRIKE_KEY) ?? "",
  );
  const [maxStrike, setMaxStrike] = useState(
    () => readStorage(OPTIONS_MAX_STRIKE_KEY) ?? "",
  );
  useEffect(() => {
    writeStorage(OPTIONS_MIN_STRIKE_KEY, minStrike);
  }, [minStrike]);
  useEffect(() => {
    writeStorage(OPTIONS_MAX_STRIKE_KEY, maxStrike);
  }, [maxStrike]);
  const [greeksPerContract, setGreeksPerContract] = useState(() => {
    const raw = readStorage(OPTIONS_GREEKS_PER_CONTRACT_KEY);
    return raw === "1" || raw === "true" || raw === "contract";
  });
  useEffect(() => {
    writeStorage(OPTIONS_GREEKS_PER_CONTRACT_KEY, greeksPerContract ? "1" : "0");
  }, [greeksPerContract]);

  const urlContract = useRef<number | null>(deepLink.contract);
  const [selection, setSelection] = useState<{
    contract: number;
    side: OptionSide;
    price?: string;
  } | null>(null);
  // Explicitly cleared by the user: keep the ticket empty instead of treating
  // `selection === null` as the first-paint default-selection state.
  const [userCleared, setUserCleared] = useState(false);
  const [seed, setSeed] = useState<TicketSeed | null>(null);
  const seedCounter = useRef(0);
  const [workspace, setWorkspace] = useState<Workspace>(() =>
    deepLink.tab === "chart" || deepLink.tab === "strategy"
      ? deepLink.tab
      : "chain",
  );
  const [sheetOpen, setSheetOpen] = useState(false);
  const isMobile = useMediaQuery("(max-width: 767px)");
  const sheetTriggerRef = useRef<HTMLButtonElement | null>(null);
  const ticketRef = useRef<HTMLElement>(null);
  const sheetWasOpen = useRef(false);
  const [marginSeed, setMarginSeed] = useState<{ nonce: number } | null>(null);
  const marginCounter = useRef(0);

  // The mobile ticket is always mounted for its live data, but only the open
  // sheet is focusable. Closing restores focus to the Trade trigger and
  // Escape closes the sheet from anywhere inside it.
  useEffect(() => {
    const ticket = ticketRef.current;
    if (!ticket) return;
    if (!isMobile) {
      ticket.removeAttribute("inert");
      sheetWasOpen.current = false;
      return;
    }
    if (sheetOpen) {
      sheetWasOpen.current = true;
      ticket.removeAttribute("inert");
      const frame = requestAnimationFrame(() => {
        const focusTarget =
          ticket.querySelector<HTMLElement>(".options-sheet-close") ??
          ticket.querySelector<HTMLElement>("button, input, select, textarea") ??
          ticket;
        focusTarget.focus({ preventScroll: true });
      });
      return () => cancelAnimationFrame(frame);
    }
    ticket.setAttribute("inert", "");
    if (!sheetWasOpen.current) return;
    sheetWasOpen.current = false;
    const frame = requestAnimationFrame(() =>
      sheetTriggerRef.current?.focus({ preventScroll: true }),
    );
    return () => cancelAnimationFrame(frame);
  }, [isMobile, sheetOpen, ready, optionsTargets.length]);

  const closeSheetOnEscape = useCallback((event: KeyboardEvent) => {
    if (event.key !== "Escape") return;
    event.preventDefault();
    setSheetOpen(false);
  }, []);
  useEffect(() => {
    if (!isMobile || !sheetOpen) return;
    window.addEventListener("keydown", closeSheetOnEscape);
    return () => window.removeEventListener("keydown", closeSheetOnEscape);
  }, [isMobile, sheetOpen, closeSheetOnEscape]);

  const selectedScope =
    activeExpiry === "all"
      ? activeChainRows
      : activeChainRows.filter((row) => row.expiryTs === activeExpiry);
  const selectedRow =
    selection === null
      ? null
      : selectedScope.find((row) => row.contract === selection.contract) ?? null;
  const deepLinkTarget = useMemo(() => {
    if (deepLink.contract === null) return null;
    return (
      targetsForUnderlying.find(
        (target) =>
          target.options_contract === deepLink.contract &&
          (deepLink.expiry === null ||
            deepLink.expiry === "all" ||
            target.options_expiry_ts === deepLink.expiry),
      ) ?? null
    );
  }, [targetsForUnderlying, deepLink.contract, deepLink.expiry]);
  const selectedContract = selection?.contract;
  // First paint waits for a real underlying mark instead of centering on the
  // median-strike display fallback. Explicit deep links and user row clicks
  // still resolve immediately.
  const awaitingUnderlyingMark =
    selection === null &&
    !userCleared &&
    activeChainRows.length > 0 &&
    underlyingMarkNum <= 0 &&
    urlContract.current === null;
  const selectedTarget = useMemo(() => {
    // Resolve strictly by contract id for an explicit selection. Never fall
    // back to the source/ATM target when a historical or unknown contract is
    // selected: the ticket must stay blocked on that contract instead of
    // silently switching to a different instrument.
    if (selectedContract !== undefined) {
      return (
        targetsForUnderlying.find(
          (target) => target.options_contract === selectedContract,
        ) ?? null
      );
    }
    if (userCleared || awaitingUnderlyingMark) return null;
    return selection === null ? deepLinkTarget : null;
  }, [
    selectedContract,
    userCleared,
    awaitingUnderlyingMark,
    selection,
    deepLinkTarget,
    targetsForUnderlying,
  ]);

  // The selected BFF target carries the LiveContract phase/revision. A
  // close-only/settling family is visible before the per-contract ledger read
  // arrives, and its banner disables new risk in the ticket.
  const selectedPhase = selectedTarget?.phase?.trim().toLowerCase() ?? "";
  const selectedPhaseLabel = phaseLabel(selectedPhase);
  const targetPhaseBlocksRisk =
    selectedTarget !== null && selectedPhase !== "" && !riskPhaseAllowed(selectedPhase);

  // Contracts update from the public mark stream (markMap) only; there is no
  // per-contract BFF `/options/v1/mark` fallback poll.
  const displayRows = useMemo(() => {
    return activeChainRows
      .filter(
        (row) =>
          !favoritesOnly ||
          favoriteStrikes.has(canonicalStrike(row.strike) ?? ""),
      )
      .map((row) => {
        const oi =
          openInterest.get(row.symbol.toUpperCase()) ?? openInterest.get(row.symbol);
        return oi
          ? {
              ...row,
              openInterest: oi.openInterest,
              openInterestUsd: oi.openInterestUsd ?? row.openInterestUsd ?? null,
            }
          : row;
      });
  }, [activeChainRows, openInterest, favoritesOnly, favoriteStrikes]);

  const privateStream = useOptionsPrivateStream(userId, ready && live);
  const account = useOptionsAccount(selectedTarget);
  const selectedContractSpec = useMemo(() => {
    const spec = account.contract;
    if (!spec) return null;
    if (
      selectedTarget?.options_contract != null &&
      spec.contractId !== selectedTarget.options_contract
    ) {
      return null;
    }
    if (selectedRow && spec.contractId !== selectedRow.contract) return null;
    return spec;
  }, [account.contract, selectedTarget?.options_contract, selectedRow]);
  const spotTarget = useMemo(
    () => targets.find((target) => target.product === "spot") ?? null,
    [targets],
  );
  const spotTargetId = spotTarget?.id ?? null;
  const [spotUsdFree, setSpotUsdFree] = useState<string | null>(null);
  const spotRequest = useRef(0);
  const spotFetchedAt = useRef(0);
  // The Add margin panel reads spot USD on demand (open/deposit switch,
  // transfer completion, manual refresh) instead of polling `/api/v1/assets`
  // every 5 s while the options page sits idle.
  const refreshSpotUsd = useCallback(() => {
    if (!spotTargetId || !live) return;
    const request = ++spotRequest.current;
    spotFetchedAt.current = Date.now();
    void getAssets(spotTargetId, userId)
      .then((assets) => {
        if (request !== spotRequest.current) return;
        const usd = assets.balances.find((balance) => balance.asset === "USD");
        setSpotUsdFree(usd?.free ?? "0");
      })
      .catch(() => undefined);
  }, [live, spotTargetId, userId]);
  useEffect(() => {
    if (!spotTargetId || !live) {
      setSpotUsdFree(null);
      return;
    }
    setSpotUsdFree(null);
    refreshSpotUsd();
    const onVisible = () => {
      if (!document.hidden && Date.now() - spotFetchedAt.current > 15_000) {
        refreshSpotUsd();
      }
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      document.removeEventListener("visibilitychange", onVisible);
      spotRequest.current += 1;
    };
  }, [spotTargetId, userId, live, refreshSpotUsd]);
  const contractDisplay = useMemo(
    () => displayForOptionContract(selectedContractSpec),
    [selectedContractSpec],
  );
  // One ledger-wide snapshot; the private stream asks for a refresh instead
  // of the page polling `/options/v1/state` once per contract target.
  const portfolio = useOptionsPortfolio(
    selectedTarget ?? source,
    userId,
    privateStream.revision,
    privateStream.snapshot,
    privateStream.connected,
  );
  const overview = portfolio.overview;
  // Retained ledger contract metadata keeps old settled/rotated contracts
  // labeled even when they no longer have a live BFF target.
  const [contractMetadata, setContractMetadata] = useState<Array<Record<string, unknown>>>([]);
  useEffect(() => {
    setContractMetadata([]);
    if (!ready || !effectiveUnderlying) return;
    let cancelled = false;
    getOptionContracts(effectiveUnderlying)
      .then((rows) => {
        if (!cancelled) setContractMetadata(rows);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [ready, effectiveUnderlying]);
  const historicalContracts = useMemo(() => {
    const map = historicalOptionContracts(contractMetadata, effectiveUnderlying);
    for (const view of overview?.positions ?? []) {
      const info = historicalOptionContract(view, effectiveUnderlying);
      if (info) map.set(view.position.contract, info);
    }
    return map;
  }, [contractMetadata, overview?.positions, effectiveUnderlying]);
  const selectedHistorical =
    selectedContract !== undefined
      ? historicalContracts.get(selectedContract)
      : undefined;
  const selectedTradingStatus =
    selectedRow?.tradingStatus ??
    selectedTarget?.tradingStatus ??
    selectedContractSpec?.tradingStatus ??
    "";
  const selectedLifecycleTiming = {
    expiryTs:
      selectedRow?.expiryTs ??
      selectedTarget?.options_expiry_ts ??
      selectedContractSpec?.expiryTs ??
      null,
    lastTradeTs:
      selectedRow?.lastTradeTs ??
      selectedTarget?.lastTradeTs ??
      selectedContractSpec?.lastTradeTs ??
      null,
    cutoffTime:
      selectedRow?.cutoffTime ??
      selectedTarget?.cutoffTime ??
      selectedContractSpec?.cutoffTime ??
      null,
    now,
  };
  const selectedLifecycle = stricterOptionStatus(
    resolveOptionLifecycle({
      phase: selectedTarget?.phase,
      contractStatus: selectedContractSpec?.status,
      tradingStatus: selectedContractSpec?.tradingStatus,
      ...selectedLifecycleTiming,
    }),
    resolveOptionLifecycle({
      phase: selectedTarget?.phase,
      contractStatus:
        selectedRow?.status ??
        selectedTarget?.status ??
        selectedHistorical?.rawStatus,
      tradingStatus:
        selectedRow?.tradingStatus ?? selectedTarget?.tradingStatus,
      ...selectedLifecycleTiming,
    }),
  );
  const selectionUnavailable =
    selectedContract !== undefined &&
    selectedRow === null &&
    !activeChainRows.some((row) => row.contract === selectedContract) &&
    selectedTarget === null;
  const selectedUnavailableLabel =
    selectedHistorical?.symbol ||
    (selectedContract !== undefined ? `contract ${selectedContract}` : "Contract");
  const blockedNotice = selectionUnavailable
    ? `${selectedUnavailableLabel} is not available for trading (${optionStatusLabel(selectedLifecycle)}).`
    : null;
  const lifecycleNotice = lifecycleBlockingNotice(selectedLifecycle);
  const activeExpiryStatus =
    activeExpiry === "all" ? undefined : expiryStatuses.get(activeExpiry);
  const expiryNotice =
    activeExpiry !== "all" && activeExpiryStatus && !activeExpiryStatus.trading
      ? `${new Date(activeExpiry).toISOString().slice(0, 10)} expiry is ${
          activeExpiryStatus.label ?? optionStatusLabel(activeExpiryStatus.status)
        } — new risk is unavailable.`
      : null;
  const lifecycleBanner =
    selectionUnavailable
      ? blockedNotice
      : lifecycleNotice ??
        expiryNotice ??
        (targetPhaseBlocksRisk
          ? `Contract is ${selectedPhaseLabel}; new risk is disabled.`
          : null);
  const market = useOptionsMarket(selectedTarget, selectedRow, selectedContractSpec);
  const { notify, notifyTransfer } = useNotifications();
  const seenOptionOrders = useRef(new Map<string, string>());
  const seenOptionTransfers = useRef(new Map<string, string>());
  useEffect(() => {
    seenOptionOrders.current.clear();
    seenOptionTransfers.current.clear();
  }, [userId, source?.id]);
  useEffect(() => {
    if (!overview) return;
    for (const row of overview.orders ?? []) {
      const id = String(row.order.id);
      const state = normalizeOptionState(row.order.state);
      const previous = seenOptionOrders.current.get(id);
      seenOptionOrders.current.set(id, state);
      if (previous === undefined || previous === state) continue;
      if (!["filled", "cancelled", "rejected", "expired"].includes(state)) continue;
      const label = orderStateLabel(row.order.state);
      const target = targetsForUnderlying.find(
        (entry) => entry.options_contract === row.order.contract,
      );
      const chainRow = activeChainRows.find(
        (entry) => entry.contract === row.order.contract,
      );
      const symbol = normalizeNotificationSymbol(
        chainRow?.symbol?.trim() ||
          target?.options_symbol?.trim() ||
          historicalContracts.get(row.order.contract)?.symbol ||
          target?.label?.trim() ||
          `contract ${row.order.contract}`,
      );
      notify(
        {
          kind: state === "filled" ? "fill" : state === "rejected" ? "rejected" : state === "expired" ? "expired" : "canceled",
          tone: state === "filled" ? "good" : state === "rejected" ? "bad" : "warn",
          title: `Options order ${label.toLowerCase()}`,
          message: `${row.order.side} ${row.order.volume} contracts · ${symbol} · ${label}`,
          symbol,
          orderId: id,
          side: row.order.side,
          price: row.order.price,
          qty: row.order.volume,
        },
        { userId, account: "options" },
      );
    }
    for (const transfer of overview.transfers ?? []) {
      const previous = seenOptionTransfers.current.get(transfer.transfer_id);
      if (previous !== undefined && previous !== transfer.state) {
        notifyTransfer(
          {
            transfer_id: transfer.transfer_id,
            direction: transfer.direction,
            state: transfer.state,
            amount: transfer.amount,
            reason: transfer.reason,
            account: "options",
          },
          { userId, account: "options" },
          "USD",
        );
      }
      seenOptionTransfers.current.set(transfer.transfer_id, transfer.state);
    }
  }, [
    overview,
    notify,
    notifyTransfer,
    targetsForUnderlying,
    activeChainRows,
    historicalContracts,
    userId,
  ]);

  // The chain still needs an ATM anchor when the cell has no pricer/checkpoint;
  // the median strike is a display fallback only and is never shown as the
  // underlying index.
  const underlyingPriceNum = useMemo(() => {
    if (underlyingMarkNum > 0) return underlyingMarkNum;
    const scoped = activeExpiry === "all"
      ? activeChainRows
      : activeChainRows.filter((row) => row.expiryTs === activeExpiry);
    return medianStrike(scoped);
  }, [underlyingMarkNum, activeChainRows, activeExpiry]);

  const atm = useMemo(
    () => atmIv(activeChainRows, activeExpiry, underlyingPriceNum),
    [activeChainRows, activeExpiry, underlyingPriceNum],
  );

  // The selected chain row is patched from the contract feed so the ticket and
  // the visible row react faster than the 1s chain poll. The full chain stays
  // on the REST snapshot; only the focused contract subscribes to depth.
  const liveRow = useMemo(() => {
    if (!selectedRow) return null;
    const bid = market.bbo.bid ?? selectedRow.bid;
    const ask = market.bbo.ask ?? selectedRow.ask;
    if (bid === selectedRow.bid && ask === selectedRow.ask) return selectedRow;
    return { ...selectedRow, bid, ask };
  }, [selectedRow, market.bbo.bid, market.bbo.ask]);

  const underlyingSamples = useUnderlyingSamples(
    liveMark?.underlyingPrice,
    liveMark?.tsMs,
  );

  // First paint selects the URL contract when present. Otherwise wait for the
  // live underlying mark before choosing the nearest ATM call so the default
  // contract is not seeded off-ATM from the median-strike display fallback. A
  // selected contract that still exists on another expiry tab falls back to
  // the new expiry's nearest row; a selection whose contract is no longer in
  // the live chain is kept blocked instead of being retargeted.
  useEffect(() => {
    if (activeChainRows.length === 0) return;
    if (userCleared) return;
    const selectRow = (row: OptionChainRow, fromUrl: boolean) => {
      if (fromUrl) {
        // A deep link names the contract the user came to see. Deep-ITM strikes
        // sit outside the default ±N ATM window, so widen this one view instead
        // of landing on a "hidden by the current filters" banner. If persisted
        // filters already include the contract, keep them across reloads.
        const visible = filterOptionChainStrikes(
          groupOptionChainStrikes(activeChainRows, activeExpiry),
          {
            window: windowSize,
            minStrike,
            maxStrike,
            underlyingPrice: underlyingPriceNum > 0 ? underlyingPriceNum : null,
          },
        );
        const hidden = !visible.some(
          (entry) =>
            entry.expiryTs === row.expiryTs && entry.value === Number(row.strike),
        );
        if (hidden) {
          setWindowSize(0);
          setMinStrike("");
          setMaxStrike("");
        }
      }
      if (fromUrl && activeExpiry !== "all" && row.expiryTs !== activeExpiry) {
        setExpiry(row.expiryTs);
      }
      const side: OptionSide = "Buy";
      const tradable = optionRowTradable(row);
      const price = tradable ? optionSeedPrice(row, side) : "";
      setSelection({ contract: row.contract, side, price });
      seedCounter.current += 1;
      if (tradable) {
        setSeed({ side, price, nonce: seedCounter.current, syncPrice: true });
      } else {
        setSeed(null);
      }
    };
    if (selection === null) {
      const urlId = urlContract.current;
      const fromUrl = deepLinkedOptionRow(activeChainRows, urlId, deepLink.expiry);
      urlContract.current = null;
      if (
        urlId !== null &&
        fromUrl === null &&
        optionSelectionBlocked(activeChainRows, urlId, false)
      ) {
        // Explicit deep link to a rotated/unavailable contract: preserve it
        // as the blocked selection rather than silently selecting a different
        // instrument.
        setSelection({ contract: urlId, side: "Buy", price: "" });
        setSeed(null);
        return;
      }
      if (fromUrl) {
        selectRow(fromUrl, true);
        return;
      }
      if (underlyingMarkNum <= 0) return;
      const row = nearestOptionRow(activeChainRows, activeExpiry, underlyingMarkNum);
      if (row) selectRow(row, false);
      return;
    }
    if (selectedRow !== null) return;
    if (
      optionSelectionBlocked(
        activeChainRows,
        selection.contract,
        selectedRow !== null,
      )
    ) {
      return;
    }
    if (underlyingMarkNum <= 0) return;
    const row = nearestOptionRow(activeChainRows, activeExpiry, underlyingMarkNum);
    if (row) selectRow(row, false);
  }, [
    activeChainRows,
    selectedRow,
    selection,
    activeExpiry,
    underlyingMarkNum,
    underlyingPriceNum,
    windowSize,
    minStrike,
    maxStrike,
    deepLink.expiry,
    userCleared,
    optionRowTradable,
  ]);

  useEffect(() => {
    const url = new URL(window.location.href);
    url.searchParams.set("view", "options");
    if (effectiveUnderlying) url.searchParams.set("underlying", effectiveUnderlying);
    if (activeExpiry === "all") url.searchParams.delete("expiry");
    else url.searchParams.set("expiry", String(activeExpiry));
    const selectedContractParam = selectedRow?.contract ?? selectedContract ?? null;
    if (selectedContractParam !== null) {
      url.searchParams.set("contract", String(selectedContractParam));
    } else {
      url.searchParams.delete("contract");
    }
    if (workspace !== "chain") url.searchParams.set("tab", workspace);
    else url.searchParams.delete("tab");
    window.history.replaceState(null, "", url);
  }, [
    effectiveUnderlying,
    activeExpiry,
    selectedRow?.contract,
    selectedContract,
    workspace,
  ]);

  const revealTicket = useCallback(() => {
    if (window.innerWidth < 768) {
      setSheetOpen(true);
      return;
    }
    if (window.innerWidth > 1200) return;
    window.requestAnimationFrame(() => {
      document
        .querySelector(".options-ticket")
        ?.scrollIntoView({ behavior: "smooth", block: "start" });
    });
  }, []);

  const select = useCallback(
    (row: OptionChainRow, side: OptionSide, price?: string) => {
      if (!optionRowTradable(row)) {
        // CloseOnly/ExpiryHalt rows still allow a reduce-only close. Seed the
        // opposite side from the user's live position instead of clearing the
        // ticket into a new-risk-blocked state.
        const size = Number(
          overview?.positions?.find(
            (view) => view.position.contract === row.contract,
          )?.position.size ?? "0",
        );
        const reduction =
          optionStatusAllowsReduction(optionRowLifecycle(row))
            ? optionReduceOnlySeed(
                size,
                side,
                row.bid ?? "",
                row.ask ?? "",
                row.mark ?? "",
                price,
              )
            : null;
        if (reduction) {
          const explicitPrice = firstPositivePrice(price);
          setUserCleared(false);
          setSelection({
            contract: row.contract,
            side: reduction.side,
            price: reduction.price,
          });
          seedCounter.current += 1;
          setSeed({
            ...reduction,
            nonce: seedCounter.current,
            syncPrice: !explicitPrice,
          });
          revealTicket();
          return;
        }
        setUserCleared(false);
        setSelection({ contract: row.contract, side, price: "" });
        setSeed(null);
        revealTicket();
        return;
      }
      const explicitPrice = firstPositivePrice(price);
      const nextPrice = explicitPrice || optionSeedPrice(row, side);
      setUserCleared(false);
      setSelection({ contract: row.contract, side, price: nextPrice });
      seedCounter.current += 1;
      setSeed({
        side,
        price: nextPrice,
        nonce: seedCounter.current,
        syncPrice: !explicitPrice,
      });
      revealTicket();
    },
    [optionRowTradable, optionRowLifecycle, overview?.positions, revealTicket],
  );

  const openMargin = useCallback(
    (row?: OptionsPositionRow) => {
      if (row) {
        if (row.marginBlockedReason) return;
        const contract = row.view.position.contract;
        const chainRow = activeChainRows.find(
          (entry) => entry.contract === contract,
        );
        const target = targetsForUnderlying.find(
          (entry) => entry.options_contract === contract,
        );
        if (!chainRow || !target) return;
        const side = selection?.side ?? "Buy";
        setUserCleared(false);
        setSelection({
          contract,
          side,
          price: firstPositivePrice(
            chainRow.mark,
            row.mark,
            row.view.mark?.mark,
            optionSeedPrice(chainRow, side),
          ),
        });
        setSeed(null);
      }
      marginCounter.current += 1;
      setMarginSeed({ nonce: marginCounter.current });
      revealTicket();
    },
    [activeChainRows, selection?.side, targetsForUnderlying, revealTicket],
  );

  const onBookPrice = useCallback(
    (price: string) => {
      if (!selectedRow) return;
      const ask = Number(liveRow?.ask ?? 0);
      const bid = Number(liveRow?.bid ?? 0);
      const value = Number(price);
      const side: OptionSide =
        ask > 0 && value >= ask ? "Buy" : bid > 0 && value <= bid ? "Sell" : selection?.side ?? "Buy";
      select(selectedRow, side, price);
    },
    [selectedRow, liveRow?.ask, liveRow?.bid, selection?.side, select],
  );

  // A mutation changes account/positions/orders, all in the overview. The
  // chain and marks are public-stream data and do not need a re-read.
  const refreshAll = useCallback(() => {
    portfolio.refresh();
  }, [portfolio.refresh]);

  // The visible chain can omit deep strikes with no live quote, but order and
  // position history still carries the ledger contract spec. Resolve the label
  // from the live chain, the target catalog, the position's embedded spec or an
  // underlying settlement row before falling back to "contract N".
  const contractLabel = useCallback(
    (contract: number) => {
      const chainRow = activeChainRows.find((row) => row.contract === contract);
      if (chainRow) return chainRow.symbol;
      const target = targetsForUnderlying.find(
        (entry) => entry.options_contract === contract,
      );
      if (target?.options_symbol?.trim()) return target.options_symbol.trim();
      const historical = historicalContracts.get(contract);
      if (historical?.symbol) return historical.symbol;
      if (target?.label) return target.label;
      if (target?.id) return target.id;
      return `contract ${contract}`;
    },
    [activeChainRows, targetsForUnderlying, historicalContracts],
  );

  const positions = useMemo<OptionsPositionRow[]>(() => {
    const fallbackTarget = portfolio.source ?? source;
    if (!fallbackTarget) return [];
    const seen = new Set<number>();
    const rows: OptionsPositionRow[] = [];
    for (const view of overview?.positions ?? []) {
      const contract = view.position.contract;
      if (seen.has(contract)) continue;
      seen.add(contract);
      const chainRow = activeChainRows.find((row) => row.contract === contract) ?? null;
      const target =
        targetsForUnderlying.find(
          (entry) => entry.options_contract === contract,
        ) ?? null;
      const info = resolvePositionOption({
        view,
        chainRow,
        target,
        underlyingHint: effectiveUnderlying,
        now,
      });
      rows.push({
        target: target ?? fallbackTarget,
        view,
        symbol: info.symbol,
        mark: chainRow?.mark ?? view.mark?.mark ?? null,
        status: info.status,
        statusLabel: info.statusLabel,
        statusTone: info.statusTone,
        settlementNote: info.settlementNote,
        closeBlockedReason: info.closeBlockedReason,
        marginBlockedReason: info.marginBlockedReason,
      });
    }
    return rows;
  }, [
    overview,
    activeChainRows,
    targetsForUnderlying,
    effectiveUnderlying,
    now,
    portfolio.source,
    source,
  ]);

  const positionByContract = useMemo(() => {
    const map = new Map<number, string>();
    for (const row of positions) {
      map.set(row.view.position.contract, row.view.position.size);
    }
    return map;
  }, [positions]);

  const settlements = useMemo(() => {
    const fallbackTarget = portfolio.source ?? source;
    const rows = [];
    for (const record of overview?.settlements ?? []) {
      const target =
        targetsForUnderlying.find(
          (entry) => entry.options_contract === record.contract,
        ) ?? fallbackTarget;
      if (!target) continue;
      rows.push({ target, record, symbol: contractLabel(record.contract) });
    }
    return rows;
  }, [overview, contractLabel, targetsForUnderlying, portfolio.source, source]);

  const transfers = useMemo(() => {
    const target = portfolio.source ?? source;
    if (!target) return [];
    return (overview?.transfers ?? []).map((transfer) => ({ target, transfer }));
  }, [overview, portfolio.source, source]);

  // The private stream's SNAPSHOT/diff carries a bounded recent-order window.
  // When History opens, load one bounded underlying-wide REST page and append
  // older pages only on explicit Load more clicks (up to the UI row/page cap);
  // merge the pushed recent rows over the loaded pages so live updates win.
  const [historyRows, setHistoryRows] = useState<OptionOrderView[] | null>(null);
  const [historyView, setHistoryView] = useState<OptionHistoryViewState>(() =>
    initialOptionHistoryViewState(0),
  );
  const historyRequest = useRef(0);
  const historyPages = useRef(0);
  const contractIds = useMemo(
    () =>
      new Set<number>([
        ...targetsForUnderlying
          .map((target) => target.options_contract)
          .filter((value): value is number => typeof value === "number"),
        ...historicalContracts.keys(),
        ...positions.map((row) => row.view.position.contract),
      ]),
    [targetsForUnderlying, historicalContracts, positions],
  );
  const scopedRecent = useMemo(() => {
    const recent = overview?.orders ?? [];
    return contractIds.size > 0
      ? recent.filter((order) => contractIds.has(order.order.contract))
      : recent;
  }, [overview?.orders, contractIds]);
  const recentWindow = useMemo(
    () => boundOptionHistoryRecent(scopedRecent),
    [scopedRecent],
  );
  const recentOrderCount = recentWindow.length;
  useEffect(() => {
    historyRequest.current += 1;
    historyPages.current = 0;
    setHistoryRows(null);
    setHistoryView(initialOptionHistoryViewState(recentOrderCount));
    // Reset only when the account/underlying session changes; recent count
    // updates flow through the next effect.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source?.id, userId, effectiveUnderlying]);
  useEffect(() => {
    setHistoryView((current) =>
      current.recent === recentOrderCount
        ? current
        : { ...current, recent: recentOrderCount },
    );
  }, [recentOrderCount]);
  const loadHistory = useCallback(
    async (append = false) => {
      if (!effectiveUnderlying) return;
      if (append) {
        if (
          historyView.status !== "loaded" ||
          historyView.loadingMore ||
          !historyView.hasMore ||
          historyView.truncated
        ) {
          return;
        }
        const before = historyView.nextBefore;
        if (!before) return;
        const request = ++historyRequest.current;
        const existing = historyRows ?? [];
        const limit = nextOptionHistoryLimit(existing.length);
        setHistoryView((current) => ({
          ...current,
          loadingMore: true,
          error: null,
        }));
        try {
          const page = await fetchOptionOrderHistoryPage({
            underlying: effectiveUnderlying,
            userId,
            before,
            open: false,
            limit,
          });
          if (historyRequest.current !== request) return;
          const pages = historyPages.current + 1;
          const merged = mergeOptionHistoryPage({
            existing,
            page,
            pages,
            before,
          });
          historyPages.current = pages;
          setHistoryRows(merged.rows);
          setHistoryView((current) => ({
            ...current,
            status: "loaded",
            loaded: merged.loaded,
            hasMore: merged.hasMore,
            loadingMore: false,
            nextBefore: merged.nextBefore,
            truncated: merged.truncated,
            error: null,
          }));
        } catch (error) {
          if (historyRequest.current !== request) return;
          setHistoryView((current) => ({
            ...current,
            loadingMore: false,
            error: humanizeDeskError(error),
          }));
        }
        return;
      }
      if (historyView.status === "loading" || historyView.status === "loaded") {
        return;
      }
      const request = ++historyRequest.current;
      historyPages.current = 0;
      setHistoryView((current) => ({
        ...current,
        status: "loading",
        loadingMore: false,
        hasMore: false,
        nextBefore: null,
        truncated: false,
        error: null,
      }));
      try {
        const page = await fetchOptionOrderHistoryPage({
          underlying: effectiveUnderlying,
          userId,
          before: null,
          open: false,
          limit: OPTION_HISTORY_PAGE_LIMIT,
        });
        if (historyRequest.current !== request) return;
        const merged = mergeOptionHistoryPage({
          existing: [],
          page,
          pages: 1,
          before: null,
        });
        historyPages.current = 1;
        setHistoryRows(merged.rows);
        setHistoryView((current) => ({
          ...current,
          status: "loaded",
          loaded: merged.loaded,
          hasMore: merged.hasMore,
          loadingMore: false,
          nextBefore: merged.nextBefore,
          truncated: merged.truncated,
          error: null,
        }));
      } catch (error) {
        if (historyRequest.current !== request) return;
        setHistoryView((current) => ({
          ...current,
          status: "error",
          loadingMore: false,
          error: humanizeDeskError(error),
        }));
      }
    },
    [effectiveUnderlying, userId, historyView, historyRows],
  );

  const relevantOrders = useMemo(() => {
    const rows = historyRows
      ? mergeOptionOrderHistory(scopedRecent, historyRows)
      : mergeOptionOrderHistory(scopedRecent, null);
    return rows.length > OPTION_HISTORY_MAX_ROWS
      ? rows.slice(0, OPTION_HISTORY_MAX_ROWS)
      : rows;
  }, [scopedRecent, historyRows]);

  // The history tab starts with a bounded recent preview, then overlays only
  // live rows inside the loaded cursor range. Older overview snapshot rows
  // never leak past the page boundary, and Load more stays the only way to
  // reveal older history.
  const historyOrders = useMemo(
    () =>
      historyRows
        ? mergeBoundedOptionHistory({ recent: recentWindow, history: historyRows })
        : recentWindow,
    [historyRows, recentWindow],
  );

  const cancel = useCallback(
    async (order: (typeof relevantOrders)[number]) => {
      const target =
        targetsForUnderlying.find(
          (entry) => entry.options_contract === order.order.contract,
        ) ?? source;
      if (!target) return;
      await cancelOptionOrder(target.id, order.order.id);
      refreshAll();
    },
    [targetsForUnderlying, source, refreshAll],
  );

  const revealSelected = useCallback(() => {
    if (!selectedRow) return;
    setExpiry(selectedRow.expiryTs);
    setWindowSize(0);
    setMinStrike("");
    setMaxStrike("");
    setFavoritesOnly(false);
    setContractSearch("");
  }, [selectedRow]);

  const pickSearchContract = useCallback(
    (contract: number) => {
      const row = activeChainRows.find((entry) => entry.contract === contract);
      if (!row) return;
      setContractSearch("");
      if (activeExpiry !== "all" && activeExpiry !== row.expiryTs) {
        setExpiry(row.expiryTs);
      }
      select(row, selection?.side ?? "Buy");
    },
    [activeChainRows, activeExpiry, select, selection?.side],
  );

  const selectPosition = useCallback(
    (row: OptionsPositionRow) => {
      const contract = row.view.position.contract;
      const size = Number(row.view.position.size);
      const chainRow = activeChainRows.find(
        (entry) => entry.contract === contract,
      );
      if (chainRow) {
        if (activeExpiry !== "all" && activeExpiry !== chainRow.expiryTs) {
          setExpiry(chainRow.expiryTs);
        }
        select(chainRow, size >= 0 ? "Sell" : "Buy");
        return;
      }
      // Rotated/expired position: select the historical contract explicitly
      // (never fall back to another live ATM contract). The ticket stays
      // blocked and shows the lifecycle state.
      setUserCleared(false);
      setSelection({
        contract,
        side: size >= 0 ? "Sell" : "Buy",
        price: firstPositivePrice(row.mark, row.view.mark?.mark),
      });
      setSeed(null);
      revealTicket();
    },
    [activeChainRows, activeExpiry, revealTicket, select],
  );

  const closePosition = useCallback(
    (row: OptionsPositionRow) => {
      if (row.closeBlockedReason) return;
      const contract = row.view.position.contract;
      const chainRow = activeChainRows.find(
        (entry) => entry.contract === contract,
      );
      if (!chainRow) return;
      const seed = optionCloseSeed(
        Number(row.view.position.size),
        chainRow.bid ?? "",
        chainRow.ask ?? "",
        chainRow.mark ?? row.mark ?? row.view.mark?.mark ?? "",
      );
      if (!seed) return;
      if (activeExpiry !== "all" && activeExpiry !== chainRow.expiryTs) {
        setExpiry(chainRow.expiryTs);
      }
      setUserCleared(false);
      setSelection({ contract, side: seed.side, price: seed.price });
      seedCounter.current += 1;
      setSeed({ ...seed, syncPrice: false, nonce: seedCounter.current });
      revealTicket();
    },
    [activeChainRows, activeExpiry, revealTicket],
  );

  const warning = chain.warning ?? account.warning ?? portfolio.warning;
  const markTs = liveMark?.tsMs ?? 0;
  // The stream is change-only, so a healthy mark does not age out just
  // because no new frame arrived. The pricer's `healthy` flag and WebSocket
  // status carry staleness; the timestamp is only shown while degraded.
  const markAge =
    liveMark && liveMark.healthy
      ? null
      : markTs > 0
        ? Math.max(0, now - markTs)
        : null;
  // A pricer-backed source reports health explicitly. The ledger-only fallback
  // has no pricer health bit, so a non-empty chain is the best available
  // freshness signal.
  const markHealthy = liveMark
    ? liveMark.healthy
    : !source?.options_pricer && activeChainRows.length > 0;
  const ticketResetKey = `${effectiveUnderlying ?? ""}|${activeExpiry}|${
    selectedContract ?? "none"
  }|${userCleared ? "cleared" : "active"}|${seed?.nonce ?? "none"}|${
    marginSeed?.nonce ?? "none"
  }`;

  // The ticket only needs the user account/margin; both are ledger-wide. The
  // contract-specific mark/risk come from the public stream and the chain row.
  const ticketState = useMemo<OptionStateView | null>(() => {
    if (!overview) return null;
    return {
      user: overview.user,
      asset: overview.asset,
      contract: selectedTarget?.options_contract ?? 0,
      account: overview.account,
      positions: overview.positions,
      transfers: overview.transfers,
      mark: null,
      risk: null,
      margin: overview.risk,
      settlement: null,
      seq: overview.seq,
    };
  }, [overview, selectedTarget?.options_contract]);

  if (!ready) {
    return (
      <div className="options-page" id="terminal-main" role="main">
        <div className="panel options-empty">
          <h1 className="sr-only">Options trading workspace</h1>
          <h2>Loading options targets…</h2>
          <p className="muted">
            {catalogError
              ? `Order desk unavailable (${humanizeDeskError(catalogError)}); retrying…`
              : "Loading available option contracts. Please wait."}
          </p>
        </div>
      </div>
    );
  }

  if (optionsTargets.length === 0) {
    return (
      <div className="options-page" id="terminal-main" role="main">
        <div className="panel options-empty">
          <h1 className="sr-only">Options trading workspace</h1>
          <h2>Options unavailable</h2>
          <p className="muted">
            No options are available for this account right now. The chain-first page appears
            here automatically once contracts are listed.
          </p>
        </div>
      </div>
    );
  }

  return (
    <div className="options-page" id="terminal-main" role="main">
      <div className="options-scroll">
      <OptionsHeader
        underlying={effectiveUnderlying ?? "OPTIONS"}
        quoteAsset={selectedContractSpec?.quoteAsset ?? "USD"}
        underlyings={underlyings}
        onUnderlying={setUnderlying}
        underlyingPrice={underlyingMarkNum > 0 ? String(underlyingMarkNum) : null}
        atmIv={atm}
        expiries={expiries}
        expiryStatuses={expiryStatuses}
        expiry={activeExpiry}
        onExpiry={setExpiry}
        window={windowSize}
        onWindow={setWindowSize}
        minStrike={minStrike}
        maxStrike={maxStrike}
        onMinStrike={setMinStrike}
        onMaxStrike={setMaxStrike}
        contractSearch={contractSearch}
        onContractSearch={setContractSearch}
        searchResults={searchResults}
        onPickContract={pickSearchContract}
        favoritesOnly={favoritesOnly}
        favoriteCount={favoriteStrikes.size}
        onFavoritesOnly={setFavoritesOnly}
        markHealthy={markHealthy}
        markAgeMs={markAge}
        privateLive={privateStream.connected}
        chainDegraded={chain.degraded}
        chainRetryInMs={chain.retryInMs}
        chainCircuitOpen={chain.circuitOpen}
        chainLastGoodAt={chain.lastGoodAt}
        now={now}
      />
      {warning ? (
        <div className="warning-banner options-warning" role="alert">{humanizeDeskError(warning)}</div>
      ) : null}
      {chain.degraded ? (
        <div
          className="warning-banner options-warning options-chain-degraded"
          role="status"
          data-options-chain="degraded"
        >
          <span>
            {chainDegradedCopy({
              retryInMs: chain.retryInMs,
              circuitOpen: chain.circuitOpen,
              hasLastGood: chain.lastGoodAt !== null,
            })}
          </span>
          <button type="button" className="chip-button" onClick={chain.refresh}>
            Retry now
          </button>
        </div>
      ) : null}
      {lifecycleBanner ? (
        <div
          className="warning-banner options-warning options-lifecycle-banner"
          role="alert"
          data-options-phase={selectedPhase || undefined}
          data-options-lifecycle={selectedLifecycle}
          data-options-trading-status={selectedTradingStatus || undefined}
          data-options-expiry-status={activeExpiryStatus?.status}
          data-options-selection={selectionUnavailable ? "unavailable" : undefined}
        >
          <span>{lifecycleBanner}</span>
          {selectionUnavailable ? (
            <button
              type="button"
              className="chip-button"
              onClick={() => {
                setUserCleared(true);
                setSelection(null);
                setSeed(null);
              }}
            >
              Clear selection
            </button>
          ) : null}
        </div>
      ) : null}
      <div className="options-main">
        <div className="options-left-column">
          <div className="options-workspace">
            <div className="options-workspace-tabs" role="tablist" aria-label="Options workspace">
              {WORKSPACES.map((entry, index) => (
                <button
                  key={entry.id}
                  id={`options-workspace-tab-${entry.id}`}
                  type="button"
                  role="tab"
                  aria-selected={workspace === entry.id}
                  aria-controls="options-workspace-panel"
                  tabIndex={workspace === entry.id ? 0 : -1}
                  className={workspace === entry.id ? "active" : ""}
                  onClick={() => setWorkspace(entry.id)}
                  onKeyDown={(event) =>
                    moveTabFocus(event, index, WORKSPACES.length, (next) =>
                      setWorkspace(WORKSPACES[next].id),
                    )
                  }
                >
                  {entry.label}
                </button>
              ))}
              <span className="muted small options-workspace-meta">
                {workspace === "strategy"
                  ? "multi-leg payoff · live IV surface"
                  : debug
                    ? market.source === "ws"
                      ? "contract WebSocket"
                      : market.source === "rest"
                        ? "REST book · 700ms"
                        : "select a contract for its book"
                    : market.source === "none"
                      ? "select a contract for its book"
                      : "live contract book"}
              </span>
              <button
                type="button"
                className={`chip-button options-greeks-toggle ${greeksPerContract ? "active" : ""}`}
                aria-pressed={greeksPerContract}
                data-options-greeks-mode={greeksPerContract ? "contract" : "share"}
                title="Toggle option Greeks between Binance-style per-share decimals and per-contract ×100 values"
                onClick={() => setGreeksPerContract((value) => !value)}
              >
                Greeks: {greeksPerContract ? "×100 contract" : "per share"}
              </button>
            </div>
            <div
              className="options-workspace-body"
              id="options-workspace-panel"
              role="tabpanel"
              aria-labelledby={`options-workspace-tab-${workspace}`}
            >
              {workspace === "chain" ? (
                <OptionsChain
                  rows={displayRows}
                  expiry={activeExpiry}
                  window={windowSize}
                  minStrike={minStrike}
                  maxStrike={maxStrike}
                  underlyingPrice={underlyingPriceNum > 0 ? underlyingPriceNum : null}
                  selectedContract={selection?.contract ?? null}
                  liveRow={liveRow}
                  side={selection?.side ?? "Buy"}
                  positions={positionByContract}
                  display={contractDisplay}
                  greeksPerContract={greeksPerContract}
                  greeksMultiplier={Number(selectedContractSpec?.multiplier ?? 100)}
                  now={now}
                  favorites={favoriteStrikes}
                  onToggleFavorite={toggleFavorite}
                  onSelect={select}
                  onReveal={revealSelected}
                />
              ) : workspace === "chart" ? (
                <div className="options-chart-view">
                  <OptionsChart
                    market={market}
                    underlyingSamples={underlyingSamples}
                    markHealthy={markHealthy}
                    indexAvailable={underlyingMarkNum > 0}
                    symbol={liveRow?.symbol ?? null}
                    priceTick={selectedContractSpec?.priceTick ?? null}
                    debug={debug}
                  />
                  <div className="options-book-col">
                    <OrderBook
                      book={market.book}
                      bbo={market.bbo}
                      note={market.note}
                      quoteAsset={selectedContractSpec?.quoteAsset ?? "USD"}
                      baseAsset="contracts"
                      display={contractDisplay}
                      lastTrade={
                        market.trades[0]
                          ? {
                              price: market.trades[0].price,
                              side: market.trades[0].side,
                            }
                          : null
                      }
                      onPrice={onBookPrice}
                    />
                    <Trades trades={market.trades} display={contractDisplay} />
                  </div>
                </div>
              ) : (
                <OptionsStrategy
                  key={effectiveUnderlying ?? "options"}
                  rows={displayRows}
                  expiry={activeExpiry}
                  underlyingPrice={underlyingPriceNum > 0 ? underlyingPriceNum : null}
                  selectedRow={liveRow ?? selectedRow}
                  selectedSide={selection?.side ?? "Buy"}
                  multiplier={Number(selectedContractSpec?.multiplier ?? 100)}
                  onTradeLeg={(row, side) => {
                    const price =
                      side === "Buy"
                        ? Number(row.ask) > 0
                          ? row.ask
                          : row.mark
                        : Number(row.bid) > 0
                          ? row.bid
                          : row.mark;
                    select(row, side, price);
                  }}
                />
              )}
            </div>
          </div>
          <OptionsBottomTabs
            positions={positions}
            orders={relevantOrders}
            historyOrders={historyOrders}
            chain={activeChainRows}
            symbolFor={contractLabel}
            display={contractDisplay}
            settlements={settlements}
            transfers={transfers}
            onSelectPosition={selectPosition}
            onClosePosition={closePosition}
            onCancel={cancel}
            onAddMargin={openMargin}
            onHistory={() => void loadHistory(false)}
            historyStatus={historyView.status}
            historyTabCount={optionHistoryTabCount(historyView)}
            historyStatusText={optionHistoryStatusText(historyView)}
            historyHasMore={historyView.hasMore}
            historyLoadingMore={historyView.loadingMore}
            onHistoryLoadMore={() => void loadHistory(true)}
            onHistoryRetry={() => void loadHistory(false)}
          />
        </div>
        <OptionTicket
          target={selectedTarget}
          contract={userCleared ? null : selectedContractSpec}
          row={userCleared ? null : liveRow}
          state={ticketState}
          orders={relevantOrders}
          transfers={overview?.transfers ?? []}
          mark={null}
          markStale={!markHealthy}
          userId={userId}
          seed={seed}
          marginSeed={marginSeed}
          resetKey={ticketResetKey}
          greeksPerContract={greeksPerContract}
          waitingForMark={awaitingUnderlyingMark}
          sheetOpen={sheetOpen}
          mobileSheet={isMobile}
          ticketRef={ticketRef}
          now={now}
          onSheetClose={() => setSheetOpen(false)}
          underlyingPrice={underlyingPriceNum > 0 ? underlyingPriceNum : null}
          spotBalance={spotUsdFree}
          onPlaced={refreshAll}
          onMarginDone={refreshAll}
          onRefreshSpot={refreshSpotUsd}
          blockedNotice={blockedNotice}
        />
      </div>
      <div className="options-foot muted small">
        <span>
          {activeChainRows.length} contract{activeChainRows.length === 1 ? "" : "s"}
          {debug
            ? ` · ${source?.options_pricer ? "pricer marks" : "reference marks"} · ${
                market.source === "ws"
                  ? "live book"
                  : market.source === "rest"
                    ? "REST book"
                    : "no book"
              }`
            : ""}
        </span>
        <span>
          ATM IV {atm ? ivLabel(atm) : "—"} · index{" "}
          {underlyingMarkNum > 0 ? underlyingMarkNum.toLocaleString("en-US", { maximumFractionDigits: 2 }) : "—"}
        </span>
      </div>
      </div>
      {isMobile && sheetOpen ? (
        <div
          className="options-sheet-backdrop"
          role="presentation"
          aria-hidden="true"
          onClick={() => setSheetOpen(false)}
        />
      ) : null}
      {isMobile && !sheetOpen ? (
        <div className="options-mobile-bar">
          <span className="options-mobile-symbol mono">
            {liveRow?.symbol ?? selectedContractSpec?.symbol ?? "Options"}
          </span>
          <button
            ref={sheetTriggerRef}
            type="button"
            className="options-sheet-trigger"
            onClick={() => setSheetOpen(true)}
            aria-label="Open trade ticket"
            aria-expanded={sheetOpen}
            aria-controls="options-ticket-panel"
          >
            Trade
          </button>
        </div>
      ) : null}
    </div>
  );
}
