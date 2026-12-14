// Options workspace: chain-first layout with the underlying/expiry strip,
// two-sided chain, margin ticket, payoff and the history/positions panel.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useOptionsAccount } from "../../hooks/useOptionsAccount";
import { useOptionsChain } from "../../hooks/useOptionsChain";
import {
  useOptionMark,
  useOptionMarkMap,
  useOptionOpenInterestMap,
  useOptionUnderlyingMark,
} from "../../hooks/useOptionMark";
import { useOptionsMarket } from "../../hooks/useOptionsMarket";
import { useOptionsPortfolio } from "../../hooks/useOptionsPortfolio";
import { useOptionsPrivateStream } from "../../hooks/useOptionsPrivateStream";
import { useLiveTab } from "../../hooks/useLiveTab";
import { useUnderlyingSamples } from "../../hooks/useUnderlyingSamples";
import {
  cancelOptionOrder,
  type OptionChainRow,
  type OptionSide,
  type OptionStateView,
} from "../../lib/options";
import { percent } from "../../lib/optionFormat";
import { optionCloseSeed, parseOptionDeepLink } from "../../lib/optionTicket";
import type { DeskTarget } from "../../lib/types";
import { OrderBook } from "../OrderBook";
import { Trades } from "../Trades";
import { OptionsBottomTabs, type OptionsPositionRow } from "./OptionsBottomTabs";
import { OptionsChain } from "./OptionsChain";
import { OptionsChart } from "./OptionsChart";
import { OptionsHeader } from "./OptionsHeader";
import { OptionTicket, type TicketSeed } from "./OptionTicket";

interface Props {
  targets: DeskTarget[];
  ready: boolean;
  /** Set while the BFF target catalog cannot be read and no list is cached. */
  catalogError?: string | null;
  userId: number;
}

type Workspace = "chain" | "chart";

function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(
    () => typeof window !== "undefined" && window.matchMedia(query).matches,
  );
  useEffect(() => {
    const media = window.matchMedia(query);
    const update = () => setMatches(media.matches);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [query]);
  return matches;
}

function optionsOf(targets: DeskTarget[]): DeskTarget[] {
  return targets.filter((target) => target.product === "options");
}

function underlyingOf(target: DeskTarget): string {
  return target.options_underlying?.trim() || "OPTIONS";
}

const RISK_PHASES = new Set(["trading", "listed", "ready"]);

function riskPhase(phase: string | undefined): boolean {
  const normalized = phase?.trim().toLowerCase() ?? "";
  return normalized === "" || RISK_PHASES.has(normalized);
}

function phaseLabel(phase: string): string {
  return phase.replaceAll("_", " ");
}

function medianStrike(rows: OptionChainRow[]): number {
  const strikes = [...new Set(rows.map((row) => Number(row.strike)))]
    .filter((value) => Number.isFinite(value) && value > 0)
    .sort((a, b) => a - b);
  if (strikes.length === 0) return 0;
  return strikes[Math.floor(strikes.length / 2)];
}

function nearestRow(
  rows: OptionChainRow[],
  expiry: number | "all",
  index: number,
): OptionChainRow | null {
  const scoped = expiry === "all" ? rows : rows.filter((row) => row.expiryTs === expiry);
  const calls = scoped.filter((row) => row.option_side === "CALL");
  const choices = calls.length > 0 ? calls : scoped;
  if (choices.length === 0) return null;
  const target = index > 0 ? index : medianStrike(scoped);
  let best = choices[0];
  let distance = Number.POSITIVE_INFINITY;
  for (const row of choices) {
    const next = Math.abs(Number(row.strike) - target);
    if (next < distance) {
      distance = next;
      best = row;
    }
  }
  return best;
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

export function OptionsPage({ targets, ready, catalogError = null, userId }: Props) {
  const live = useLiveTab();
  const deepLink = useRef(parseOptionDeepLink(window.location.search)).current;
  // Give the public mark socket a moment to populate before starting the REST
  // mark fallback. The chain snapshot covers the first paint.
  const bootAt = useRef(Date.now()).current;
  const bootReady = Date.now() - bootAt >= 5000;
  const optionsTargets = useMemo(() => optionsOf(targets), [targets]);
  const underlyings = useMemo(
    () => [...new Set(optionsTargets.map(underlyingOf))].sort(),
    [optionsTargets],
  );
  const [underlying, setUnderlying] = useState<string | null>(() => deepLink.underlying);
  const effectiveUnderlying =
    underlying && underlyings.includes(underlying) ? underlying : underlyings[0] ?? null;

  useEffect(() => {
    if (underlying === null && effectiveUnderlying) setUnderlying(effectiveUnderlying);
  }, [underlying, effectiveUnderlying]);

  const targetsForUnderlying = useMemo(
    () =>
      optionsTargets.filter(
        (target) => !effectiveUnderlying || underlyingOf(target) === effectiveUnderlying,
      ),
    [optionsTargets, effectiveUnderlying],
  );
  const source = useMemo(
    () =>
      targetsForUnderlying.find((target) => target.options_pricer) ??
      targetsForUnderlying[0] ??
      null,
    [targetsForUnderlying],
  );

  const markMap = useOptionMarkMap(source);
  const chain = useOptionsChain(targetsForUnderlying, source, effectiveUnderlying, markMap);
  const expiries = useMemo(
    () => [...new Set(chain.rows.map((row) => row.expiryTs))].sort((a, b) => a - b),
    [chain.rows],
  );
  const [expiry, setExpiry] = useState<number | "all" | null>(() => deepLink.expiry);
  const nearestExpiry = useMemo(() => {
    const now = Date.now();
    return expiries.find((ts) => ts > now) ?? expiries[expiries.length - 1] ?? null;
  }, [expiries]);
  const activeExpiry: number | "all" = expiry ?? nearestExpiry ?? "all";
  // OI is sequenced per expiry; only subscribe the expiry that is displayed.
  const openInterestRows = useMemo(
    () =>
      activeExpiry === "all"
        ? chain.rows
        : chain.rows.filter((row) => row.expiryTs === activeExpiry),
    [chain.rows, activeExpiry],
  );
  const openInterest = useOptionOpenInterestMap(
    source?.options_underlying ?? "",
    openInterestRows,
  );
  // The published market-data mark drives the header/chart; the BFF poll is
  // the fallback only while the options-mark stream is unavailable.
  const streamMark = useOptionUnderlyingMark(source);
  const liveMark = streamMark?.status === "connected" ? streamMark : null;
  const sourceMark = useOptionMark(liveMark || !bootReady ? null : source);

  useEffect(() => {
    if (expiry === "all") return;
    if (expiries.length === 0) return;
    if (expiry !== null && expiries.includes(expiry)) return;
    setExpiry(nearestExpiry ?? "all");
  }, [expiry, expiries, nearestExpiry]);

  const [windowSize, setWindowSize] = useState(() => {
    const raw = localStorage.getItem("matchengine-options-window");
    const stored = raw === null ? Number.NaN : Number(raw);
    return Number.isFinite(stored) && stored >= 0 ? stored : 10;
  });
  useEffect(() => {
    localStorage.setItem("matchengine-options-window", String(windowSize));
  }, [windowSize]);
  const [minStrike, setMinStrike] = useState("");
  const [maxStrike, setMaxStrike] = useState("");

  const urlContract = useRef<number | null>(deepLink.contract);
  const [selection, setSelection] = useState<{
    contract: number;
    side: OptionSide;
    price?: string;
  } | null>(null);
  const [seed, setSeed] = useState<TicketSeed | null>(null);
  const seedCounter = useRef(0);
  const [workspace, setWorkspace] = useState<Workspace>(() =>
    deepLink.tab === "chart" ? "chart" : "chain",
  );
  const [sheetOpen, setSheetOpen] = useState(false);
  const isMobile = useMediaQuery("(max-width: 767px)");
  const [marginSeed, setMarginSeed] = useState<{ nonce: number } | null>(null);
  const marginCounter = useRef(0);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);

  const selectedRow =
    selection === null
      ? null
      : chain.rows.find((row) => row.contract === selection.contract) ?? null;
  const selectedTarget = useMemo(() => {
    // Resolve by contract id, not by the visible chain row: a deep strike can
    // be absent from the pricer chain while the user still holds a position.
    // The deep link seeds the first render so the ledger-wide overview is
    // addressed by the selected contract instead of the family's first one.
    const contract = selection?.contract ?? deepLink.contract ?? undefined;
    if (contract === undefined) return source;
    return (
      targetsForUnderlying.find(
        (target) => target.options_contract === contract,
      ) ?? source
    );
  }, [selection?.contract, deepLink.contract, targetsForUnderlying, source]);

  // The selected BFF target carries the LiveContract phase/revision. A
  // close-only/settling family is visible before the per-contract ledger read
  // arrives, and its banner disables new risk in the ticket.
  const selectedPhase = selectedTarget?.phase?.trim().toLowerCase() ?? "";
  const selectedPhaseLabel = phaseLabel(selectedPhase);
  const phaseBlocksRisk = selectedPhase !== "" && !riskPhase(selectedPhase);

  // Contracts with an active public mark stream update the chain row. A
  // listed contract whose mark is not published yet keeps a small per-contract
  // BFF mark fallback (3 s), never the old per-target state fan-out.
  const selectedContractId = selectedTarget?.options_contract ?? null;
  const selectedTick =
    selectedContractId === null ? undefined : markMap.get(selectedContractId);
  const selectedStreamFresh =
    selectedTick !== undefined && selectedTick.tsMs > 0 && now - selectedTick.tsMs < 5000;
  const selectedFallbackMark = useOptionMark(
    selectedTarget && bootReady && !selectedStreamFresh ? selectedTarget : null,
  );

  // Keep the selected row's mark in sync when it uses the per-contract BFF
  // fallback (listed contracts without a published optionMarkPrice frame).
  const displayRows = useMemo(() => {
    return chain.rows.map((row) => {
      const oi = openInterest.get(row.symbol);
      const fallback =
        selectedFallbackMark && row.contract === selectedContractId
          ? selectedFallbackMark
          : null;
      if (!oi && !fallback) return row;
      const next = oi ? { ...row, openInterest: oi } : row;
      if (!fallback) return next;
      return {
        ...next,
        mark: fallback.markPrice || next.mark,
        iv: fallback.markIV || next.iv,
        bidIv: fallback.bidIV,
        askIv: fallback.askIV,
        greeks: {
          delta: fallback.delta,
          gamma: fallback.gamma,
          vega: fallback.vega,
          theta: fallback.theta,
          rho: fallback.rho,
        },
        stressImPerContract: fallback.stressInitialMargin,
        stressMmPerContract: fallback.stressMaintenanceMargin,
        tsMs: fallback.tsMs || next.tsMs,
      };
    });
  }, [chain.rows, openInterest, selectedContractId, selectedFallbackMark]);

  const privateStream = useOptionsPrivateStream(userId, ready && live);
  const account = useOptionsAccount(selectedTarget);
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
  const market = useOptionsMarket(selectedTarget, selectedRow, account.contract);

  const underlyingMarkNum = useMemo(() => {
    const markPrice = Number(liveMark?.underlyingPrice ?? sourceMark?.underlyingPrice ?? 0);
    return Number.isFinite(markPrice) && markPrice > 0 ? markPrice : 0;
  }, [liveMark, sourceMark]);
  // The chain still needs an ATM anchor when the cell has no pricer/checkpoint;
  // the median strike is a display fallback only and is never shown as the
  // underlying index.
  const underlyingPriceNum = useMemo(() => {
    if (underlyingMarkNum > 0) return underlyingMarkNum;
    const scoped = activeExpiry === "all"
      ? chain.rows
      : chain.rows.filter((row) => row.expiryTs === activeExpiry);
    return medianStrike(scoped);
  }, [underlyingMarkNum, chain.rows, activeExpiry]);

  const atm = useMemo(
    () => atmIv(chain.rows, activeExpiry, underlyingPriceNum),
    [chain.rows, activeExpiry, underlyingPriceNum],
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
    liveMark?.underlyingPrice ?? sourceMark?.underlyingPrice,
    liveMark?.tsMs ?? (sourceMark?.underlyingTsMs || sourceMark?.tsMs),
  );

  // First paint selects the URL contract when present, otherwise the nearest
  // ATM call. A selected contract that disappears after a filter/series change
  // falls back to the new nearest row.
  useEffect(() => {
    if (chain.rows.length === 0 || selectedRow) return;
    const fromUrl = urlContract.current === null
      ? null
      : chain.rows.find((row) => row.contract === urlContract.current) ?? null;
    urlContract.current = null;
    const row = fromUrl ?? nearestRow(chain.rows, activeExpiry, underlyingPriceNum);
    if (!row) return;
    if (fromUrl) {
      // A deep link names the contract the user came to see. Deep-ITM strikes
      // sit outside the default ±N ATM window, so widen this one view instead
      // of landing on a "hidden by the current filters" banner.
      setWindowSize(0);
      setMinStrike("");
      setMaxStrike("");
    }
    if (fromUrl && activeExpiry !== "all" && row.expiryTs !== activeExpiry) {
      setExpiry(row.expiryTs);
    }
    const side: OptionSide = "Buy";
    const price = Number(row.ask) > 0 ? row.ask : row.mark;
    setSelection({ contract: row.contract, side, price });
    seedCounter.current += 1;
    setSeed({ side, price, nonce: seedCounter.current });
  }, [chain.rows, selectedRow, activeExpiry, underlyingPriceNum]);

  useEffect(() => {
    const url = new URL(window.location.href);
    url.searchParams.set("view", "options");
    if (effectiveUnderlying) url.searchParams.set("underlying", effectiveUnderlying);
    if (activeExpiry === "all") url.searchParams.delete("expiry");
    else url.searchParams.set("expiry", String(activeExpiry));
    if (selectedRow) url.searchParams.set("contract", String(selectedRow.contract));
    else url.searchParams.delete("contract");
    if (workspace === "chart") url.searchParams.set("tab", "chart");
    else url.searchParams.delete("tab");
    window.history.replaceState(null, "", url);
  }, [effectiveUnderlying, activeExpiry, selectedRow?.contract, workspace]);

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
      const nextPrice = price || (Number(row.mark) > 0 ? row.mark : row.last);
      setSelection({ contract: row.contract, side, price: nextPrice });
      seedCounter.current += 1;
      setSeed({ side, price: nextPrice, nonce: seedCounter.current });
      revealTicket();
    },
    [revealTicket],
  );

  const openMargin = useCallback(
    (row?: OptionsPositionRow) => {
      if (row) {
        const contract = row.view.position.contract;
        const chainRow = chain.rows.find(
          (entry) => entry.contract === contract,
        );
        setSelection({
          contract,
          side: selection?.side ?? "Buy",
          price:
            chainRow?.mark ??
            row.mark ??
            row.view.mark?.mark ??
            "",
        });
      }
      marginCounter.current += 1;
      setMarginSeed({ nonce: marginCounter.current });
      revealTicket();
    },
    [chain.rows, selection?.side, revealTicket],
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
  // position history still carries the numeric ledger contract. Resolve the
  // label from the target catalog before falling back to "contract N".
  const contractLabel = useCallback(
    (contract: number) => {
      const chainRow = chain.rows.find((row) => row.contract === contract);
      if (chainRow) return chainRow.symbol;
      const target = targetsForUnderlying.find(
        (entry) => entry.options_contract === contract,
      );
      return target?.label ?? target?.id ?? `contract ${contract}`;
    },
    [chain.rows, targetsForUnderlying],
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
      const chainRow = chain.rows.find((row) => row.contract === contract);
      rows.push({
        target:
          targetsForUnderlying.find(
            (target) => target.options_contract === contract,
          ) ?? fallbackTarget,
        view,
        symbol: contractLabel(contract),
        mark: chainRow?.mark ?? view.mark?.mark ?? null,
      });
    }
    return rows;
  }, [
    overview,
    chain.rows,
    contractLabel,
    targetsForUnderlying,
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

  const relevantOrders = useMemo(() => {
    const rows = overview?.orders ?? [];
    const contractIds = new Set(
      targetsForUnderlying
        .map((target) => target.options_contract)
        .filter((value): value is number => typeof value === "number"),
    );
    if (contractIds.size === 0) return rows;
    return rows.filter((order) => contractIds.has(order.order.contract));
  }, [overview, targetsForUnderlying]);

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
  }, [selectedRow]);

  const selectPosition = useCallback(
    (row: OptionsPositionRow) => {
      const chainRow = chain.rows.find(
        (entry) => entry.contract === row.view.position.contract,
      );
      if (!chainRow) return;
      const size = Number(row.view.position.size);
      select(chainRow, size >= 0 ? "Sell" : "Buy");
    },
    [chain.rows, select],
  );

  const closePosition = useCallback(
    (row: OptionsPositionRow) => {
      const contract = row.view.position.contract;
      const chainRow = chain.rows.find(
        (entry) => entry.contract === contract,
      );
      const seed = optionCloseSeed(
        Number(row.view.position.size),
        chainRow?.bid ?? "",
        chainRow?.ask ?? "",
        chainRow?.mark ?? row.mark ?? row.view.mark?.mark ?? "",
      );
      if (!seed) return;
      setSelection({ contract, side: seed.side, price: seed.price });
      seedCounter.current += 1;
      setSeed({ ...seed, nonce: seedCounter.current });
      revealTicket();
    },
    [chain.rows, revealTicket],
  );

  const warning = chain.warning ?? account.warning ?? portfolio.warning;
  const markTs =
    liveMark?.tsMs ?? sourceMark?.underlyingTsMs ?? sourceMark?.tsMs ?? 0;
  const markAge = markTs > 0 ? Math.max(0, now - markTs) : null;
  // A pricer-backed source reports health explicitly. The ledger-only fallback
  // has no pricer health bit, so a non-empty chain is the best available
  // freshness signal.
  const markHealthy = liveMark
    ? liveMark.healthy && (markAge === null || markAge < 5000)
    : sourceMark
      ? (sourceMark.healthy || !source?.options_pricer) &&
        (markAge === null || markAge < 5000)
      : chain.rows.length > 0;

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
      <div className="options-page">
        <div className="panel options-empty">
          <h2>Loading options targets…</h2>
          <p className="muted">
            {catalogError
              ? `Order desk unavailable (${catalogError}); retrying the target catalog.`
              : "Reading the order BFF backend list."}
          </p>
        </div>
      </div>
    );
  }

  if (optionsTargets.length === 0) {
    return (
      <div className="options-page">
        <div className="panel options-empty">
          <h2>No options target</h2>
          <p className="muted">
            Add an options target to the order BFF (`product: "options"`) and a listed
            contract to the options ledger. The chain-first page appears here automatically.
          </p>
        </div>
      </div>
    );
  }

  return (
    <div className="options-page">
      <OptionsHeader
        underlying={effectiveUnderlying ?? "OPTIONS"}
        quoteAsset={account.contract?.quoteAsset ?? "USD"}
        underlyings={underlyings}
        onUnderlying={setUnderlying}
        underlyingPrice={underlyingMarkNum > 0 ? String(underlyingMarkNum) : null}
        atmIv={atm}
        expiries={expiries}
        expiry={activeExpiry}
        onExpiry={setExpiry}
        window={windowSize}
        onWindow={setWindowSize}
        minStrike={minStrike}
        maxStrike={maxStrike}
        onMinStrike={setMinStrike}
        onMaxStrike={setMaxStrike}
        markHealthy={markHealthy}
        markAgeMs={markAge}
        privateLive={privateStream.connected}
        now={now}
      />
      {warning ? <div className="warning-banner options-warning">{warning}</div> : null}
      {phaseBlocksRisk ? (
        <div className="warning-banner options-warning" data-options-phase={selectedPhase}>
          Contract is {selectedPhaseLabel}; new risk is disabled. Cancels and reduce-only
          orders remain available.
        </div>
      ) : null}
      <div className="options-main">
        <div className="options-left-column">
          <div className="options-workspace">
            <div className="options-workspace-tabs" role="tablist" aria-label="Options workspace">
              <button
                type="button"
                className={workspace === "chain" ? "active" : ""}
                onClick={() => setWorkspace("chain")}
              >
                Chain
              </button>
              <button
                type="button"
                className={workspace === "chart" ? "active" : ""}
                onClick={() => setWorkspace("chart")}
              >
                Chart & book
              </button>
              <span className="muted small options-workspace-meta">
                {market.source === "ws"
                  ? "contract WebSocket"
                  : market.source === "rest"
                    ? "REST book · 700ms"
                    : "select a contract for its book"}
              </span>
            </div>
            <div className="options-workspace-body">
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
                  onSelect={select}
                  onReveal={revealSelected}
                />
              ) : (
                <div className="options-chart-view">
                  <OptionsChart
                    market={market}
                    underlyingSamples={underlyingSamples}
                    markHealthy={markHealthy}
                    indexAvailable={underlyingMarkNum > 0}
                    symbol={liveRow?.symbol ?? null}
                  />
                  <div className="options-book-col">
                    <OrderBook
                      book={market.book}
                      bbo={market.bbo}
                      note={market.note}
                      quoteAsset={account.contract?.quoteAsset ?? "USD"}
                      baseAsset="contracts"
                      tick={account.contract?.priceTick}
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
                    <Trades trades={market.trades} />
                  </div>
                </div>
              )}
            </div>
          </div>
          <OptionsBottomTabs
            positions={positions}
            orders={relevantOrders}
            chain={chain.rows}
            symbolFor={contractLabel}
            settlements={settlements}
            transfers={transfers}
            onSelectPosition={selectPosition}
            onClosePosition={closePosition}
            onCancel={cancel}
            onAddMargin={openMargin}
          />
        </div>
        <OptionTicket
          target={selectedTarget}
          contract={account.contract}
          row={liveRow}
          state={ticketState}
          mark={selectedFallbackMark}
          userId={userId}
          seed={seed}
          marginSeed={marginSeed}
          sheetOpen={sheetOpen}
          onSheetClose={() => setSheetOpen(false)}
          underlyingPrice={underlyingPriceNum > 0 ? underlyingPriceNum : null}
          onPlaced={refreshAll}
          onMarginDone={refreshAll}
        />
      </div>
      {isMobile && sheetOpen ? (
        <div className="options-sheet-backdrop" onClick={() => setSheetOpen(false)} />
      ) : null}
      {isMobile && !sheetOpen ? (
        <button type="button" className="options-sheet-trigger" onClick={() => setSheetOpen(true)}>
          Trade
        </button>
      ) : null}
      <div className="options-foot muted small">
        <span>
          {chain.rows.length} contract{chain.rows.length === 1 ? "" : "s"} ·{" "}
          {source?.options_pricer ? "pricer marks" : "ledger marks"} ·{" "}
          {market.source === "ws" ? "live book" : market.source === "rest" ? "REST book" : "no book"}
        </span>
        <span>
          ATM IV {percent(atm)} · index{" "}
          {underlyingMarkNum > 0 ? underlyingMarkNum.toLocaleString() : "—"}
        </span>
      </div>
    </div>
  );
}
