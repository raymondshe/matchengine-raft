// Spot grid workspace, styled after the Binance spot-grid bot terminal.
//
// Grids run on existing spot targets (GBP/USD, SPYI/USD, ...). The BFF returns
// the target's actual tick/lot rules and suggested band/reference derived from
// the live book. Child orders are ledger intents that dispatch to the target's
// matching engine. The grid list/detail views consume the dedicated GRID_*
// projection on the private desk socket, with scoped REST as the fallback.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  EMPTY_GRID_FORM,
  EMPTY_GRID_MARKET,
  GRID_MAX_GRID_COUNT,
  applyGridAlertList,
  applyGridUpdate,
  buildGridCreateBody,
  canRunGridAction,
  createGrid,
  defaultsForTarget,
  formatGridPriceText,
  formatGridPrice,
  gridDrainStatus,
  gridListFromSnapshot,
  getGrids,
  gridBandPreview,
  gridIsLiveStatus,
  GRID_MARKET_BAR_LIMIT,
  gridMarketSnapshotFromBars,
  gridMarketStatsFromDay,
  gridRangePercent,
  gridRules,
  gridValuesPreview,
  groupGridAlerts,
  newGridTransferId,
  parseGridKlines,
  replaceGridInList,
  runGridAction,
  setGridPolicy,
  transferGridFunds,
  upsertGridAlert,
  validateGridForm,
  type GridAction,
  type GridAlert,
  type GridAlertsByStrategy,
  type GridBandPreview,
  type GridFormValues,
  type GridFundsDirection,
  type GridListResponse,
  type GridMarketSnapshot,
  type GridRules,
  type GridStreamAlert,
  type GridStreamSnapshot,
  type GridStreamUpdate,
  type GridView,
} from "../../lib/grid";
import { BarStore, chartIntervalLabel } from "../../lib/bars";
import { feedSymbolForTarget } from "../../lib/catalog";
import type { ChartIndicatorKey } from "../../lib/indicators";
import {
  readStoredChartIndicators,
  writeStoredChartIndicators,
} from "../../lib/persistence";
import { formatAmount, formatAmountCompact } from "../../lib/format";
import {
  createSingleFlight,
  type SingleFlight,
} from "../../lib/refresh";
import { formatLocalDateTime } from "../../lib/time";
import type { DeskTarget } from "../../lib/types";
import { use24hStats } from "../../hooks/use24hStats";
import { useGridStream } from "../../hooks/useGridStream";
import { useMarketFeed } from "../../hooks/useMarketFeed";
import { BotEmptyState, BotMetricGrid, BotRangeMeter, BotStatusPill, botProductLabel } from "../bots/BotWidgets";
import { ChartIndicatorControls, ChartIntervalToggle } from "../ChartControls";
import { GridDetailPanel } from "./GridDetailPanel";
import { GridPriceChart, type GridChartLine, type GridChartRange } from "./GridPriceChart";

interface Props {
  targets: DeskTarget[];
  ready: boolean;
  catalogError?: string | null;
  userId: number;
}

type GridFilter = "all" | "live" | "history";

interface GridRefreshContext {
  target: string;
  userId: number;
  seq: number;
}

function errorText(error: unknown): string {
  if (error instanceof Error && error.message) return error.message;
  return "request failed";
}

function GridRangeFallback({
  preview,
  decimals,
  quoteAsset,
}: {
  preview: GridBandPreview | null;
  decimals: number;
  quoteAsset: string;
}) {
  if (!preview) {
    return (
      <div className="grid-chart-placeholder">
        <span className="grid-chart-placeholder-icon" aria-hidden="true">
          ⠿
        </span>
        <strong>Grid preview</strong>
        <span>Enter a valid lower and upper price to preview the ladder.</span>
      </div>
    );
  }
  const marker =
    preview.reference !== null
      ? gridRangePercent(preview.reference, preview.lower, preview.upper)
      : null;
  return (
    <div
      className="grid-range-fallback"
      role="img"
      aria-label={`Grid ladder from ${formatGridPrice(preview.lower, decimals)} to ${formatGridPrice(
        preview.upper,
        decimals,
      )} with ${preview.levels.length} levels`}
    >
      <div className="grid-range-fallback-head">
        <span>Price ladder</span>
        <span>
          {preview.levels.length} levels · {formatGridPrice(preview.interval, decimals)} step
        </span>
      </div>
      <div className="grid-range-fallback-stage">
        <div className="grid-range-fallback-axis">
          <span>{formatGridPrice(preview.upper, decimals)}</span>
          <span>{formatGridPrice(preview.lower, decimals)}</span>
        </div>
        <div className="grid-range-fallback-ladder">
          <span className="grid-range-fallback-bound upper" />
          <span className="grid-range-fallback-bound lower" />
          {preview.levels.map((level, index) => {
            const pct = gridRangePercent(level, preview.lower, preview.upper);
            const below =
              preview.reference !== null && level < preview.reference;
            return (
              <span
                key={`${level}:${index}`}
                className={`grid-range-fallback-rung ${below ? "buy" : "sell"}`}
                style={{ bottom: `${pct}%` }}
              />
            );
          })}
          {marker !== null ? (
            <span className="grid-range-fallback-ref" style={{ bottom: `${marker}%` }}>
              <em>
                Ref {preview.reference !== null ? formatGridPrice(preview.reference, decimals) : ""}
              </em>
            </span>
          ) : null}
        </div>
      </div>
      <div className="grid-range-fallback-foot">
        <span className="buy">Buy rungs</span>
        <span className="sell">Sell rungs</span>
        <span>{quoteAsset} quotes</span>
      </div>
    </div>
  );
}

function GridCard({
  grid,
  target,
  priceDecimals,
  userId,
  busy,
  selected,
  alerts,
  onToggleDetail,
  onGridUpdated,
  onError,
}: {
  grid: GridView;
  target: string;
  priceDecimals: number;
  userId: number;
  busy: string | null;
  selected: boolean;
  alerts: GridAlert[];
  onToggleDetail: () => void;
  onGridUpdated: (grid: GridView) => void;
  onError: (message: string | null) => void;
}) {
  const assets = grid.funds.map((fund) => fund.asset);
  const [direction, setDirection] = useState<GridFundsDirection>("add");
  const [asset, setAsset] = useState(grid.quote_asset || assets[0] || "");
  const [amount, setAmount] = useState("");
  const [localBusy, setLocalBusy] = useState(false);
  const transferIdRef = useRef("");
  const effectiveAsset = assets.includes(asset) ? asset : assets[0] ?? "";
  const preview = gridValuesPreview(
    grid.lower_price,
    grid.upper_price,
    grid.grid_count,
    grid.reference_price,
    grid.quantity_per_grid,
  );
  const referenceNumber = Number(grid.reference_price ?? grid.start_trigger_price ?? "");
  const reference = Number.isFinite(referenceNumber) && referenceNumber > 0 ? referenceNumber : null;
  const drain = gridDrainStatus(grid);

  useEffect(() => {
    transferIdRef.current = "";
  }, [direction, effectiveAsset, amount, grid.strategy_id]);

  const runAction = async (action: GridAction) => {
    setLocalBusy(true);
    onError(null);
    try {
      const updated = await runGridAction(target, userId, grid.strategy_id, action);
      onGridUpdated(updated);
    } catch (error) {
      onError(errorText(error));
    } finally {
      setLocalBusy(false);
    }
  };

  const runTransfer = async () => {
    setLocalBusy(true);
    onError(null);
    if (!transferIdRef.current) transferIdRef.current = newGridTransferId(grid.strategy_id);
    try {
      const updated = await transferGridFunds(
        target,
        userId,
        grid.strategy_id,
        direction,
        effectiveAsset,
        amount,
        transferIdRef.current,
      );
      transferIdRef.current = "";
      onGridUpdated(updated);
      setAmount("");
    } catch (error) {
      onError(errorText(error));
    } finally {
      setLocalBusy(false);
    }
  };

  const actions: { action: GridAction; label: string }[] = [
    { action: "pause", label: "Pause" },
    { action: "resume", label: "Resume" },
    { action: "stop", label: "Stop" },
    { action: "close", label: "Close" },
  ];

  return (
    <article className={`grid-bot-card ${selected ? "selected" : ""}`} data-strategy-id={grid.strategy_id}>
      <header className="grid-bot-head">
        <div className="grid-bot-identity">
          <span className="grid-asset-orb small" aria-hidden="true">
            {grid.base_asset.slice(0, 1)}
          </span>
          <div>
            <h3>{grid.symbol}</h3>
            <p>
              {botProductLabel("spot")} Grid #{grid.strategy_id} · {grid.spacing} · rev {grid.revision}
            </p>
          </div>
        </div>
        <BotStatusPill status={grid.status} />
      </header>

      {drain ? (
        <div
          className={`grid-drain-status ${drain.active ? "active" : "done"}`}
          role="status"
        >
          <strong>{drain.label}</strong>
          <span>{drain.detail}</span>
        </div>
      ) : null}
      {alerts.length > 0 ? (
        <ul className="grid-alerts" aria-label="Grid alerts">
          {alerts.map((alert) => (
            <li key={alert.alertId} className={`grid-alert ${alert.severity}`}>
              <strong>{alert.kind.replaceAll("_", " ")}</strong>
              <span>{alert.message}</span>
            </li>
          ))}
        </ul>
      ) : null}

      <BotRangeMeter preview={preview} reference={reference} priceDecimals={priceDecimals} />

      <BotMetricGrid
        items={[
          { label: "Working orders", value: grid.working_children },
          { label: "Grids", value: grid.grid_count },
          {
            label: "Qty / grid",
            value: formatAmount(grid.quantity_per_grid),
            small: grid.base_asset,
          },
          {
            label: "Interval",
            value: preview ? formatGridPrice(preview.interval, priceDecimals) : "—",
          },
        ]}
      />

      <div className="grid-bot-chips">
        <span>
          Filled {formatAmount(grid.filled_qty ?? "0")} {grid.base_asset}
        </span>
        {grid.take_profit_price ? (
          <span>TP {formatGridPriceText(grid.take_profit_price, priceDecimals)}</span>
        ) : null}
        {grid.stop_loss_price ? (
          <span>SL {formatGridPriceText(grid.stop_loss_price, priceDecimals)}</span>
        ) : null}
        {grid.start_trigger_price ? (
          <span>
            Trigger {grid.start_trigger_direction ?? "above"}{" "}
            {formatGridPriceText(grid.start_trigger_price, priceDecimals)}
          </span>
        ) : null}
        {grid.range_action ? <span>Range exit: {grid.range_action}</span> : null}
        {grid.dormant_levels && grid.dormant_levels.length > 0 ? (
          <span title={`Dormant levels: ${grid.dormant_levels.join(", ")}`}>
            Dormant {grid.dormant_levels.length}
          </span>
        ) : null}
        {grid.stop_reason ? <span>Reason: {grid.stop_reason}</span> : null}
        {grid.pending_action ? (
          <span className="warn" title={grid.pending_action.reason}>
            Pending: {grid.pending_action.kind} · {grid.pending_action.reason}
          </span>
        ) : null}
        <span>Created {formatLocalDateTime(grid.created_ts_ms)}</span>
      </div>

      <div className="grid-bot-actions">
        {actions.map(({ action, label }) => (
          <button
            key={action}
            type="button"
            className={`grid-action-btn ${
              action === "stop" || action === "close" ? "danger" : ""
            } ${action === "resume" ? "primary" : ""}`}
            disabled={localBusy || busy !== null || !canRunGridAction(grid.status, action)}
            onClick={() => void runAction(action)}
          >
            {label}
          </button>
        ))}
        <button
          type="button"
          className="grid-action-btn detail"
          aria-expanded={selected}
          onClick={onToggleDetail}
        >
          {selected ? "Hide details" : "Details"}
        </button>
      </div>

      <details className="grid-manage">
        <summary>
          <span>Funds &amp; transfers</span>
          <span className="grid-manage-summary">
            {grid.funds.map((fund) => `${fund.asset} ${formatAmountCompact(fund.takeable, 4)}`).join(" · ")}
          </span>
        </summary>
        <div className="grid-manage-body">
          <table className="grid-funds">
            <thead>
              <tr>
                <th>Asset</th>
                <th className="num">Available</th>
                <th className="num">Held</th>
                <th className="num">Takeable</th>
              </tr>
            </thead>
            <tbody>
              {grid.funds.map((fund) => (
                <tr key={fund.asset}>
                  <td>{fund.asset}</td>
                  <td className="num">{formatAmount(fund.available)}</td>
                  <td className="num">{formatAmount(fund.held)}</td>
                  <td className="num">{formatAmount(fund.takeable)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          <div className="grid-transfer-tabs" role="group" aria-label="Funds direction">
            <button
              type="button"
              className={direction === "add" ? "active" : ""}
              onClick={() => setDirection("add")}
            >
              Add funds
            </button>
            <button
              type="button"
              className={direction === "take" ? "active" : ""}
              onClick={() => setDirection("take")}
            >
              Take funds
            </button>
          </div>
          <div className="grid-transfer">
            <select
              value={effectiveAsset}
              onChange={(event) => setAsset(event.target.value)}
              aria-label="Asset"
            >
              {assets.map((code) => (
                <option key={code} value={code}>
                  {code}
                </option>
              ))}
            </select>
            <input
              value={amount}
              onChange={(event) => setAmount(event.target.value)}
              inputMode="decimal"
              placeholder={`Amount (${effectiveAsset})`}
              aria-label="Amount"
            />
            <button
              type="button"
              className="grid-action-btn primary"
              disabled={localBusy || busy !== null || !amount.trim() || !effectiveAsset}
              onClick={() => void runTransfer()}
            >
              {direction === "add" ? "Add" : "Take"}
            </button>
          </div>
          <p className="grid-transfer-note">
            Transfer ids are reused on retries; history appears in Details → Transfers.
          </p>
        </div>
      </details>
    </article>
  );
}

export function GridPage({ targets, ready, catalogError, userId }: Props) {
  const { interval, setInterval_, subscribeFeed } = useMarketFeed();
  const spotTargets = useMemo(
    () => targets.filter((target) => target.product === "spot"),
    [targets],
  );
  const [target, setTarget] = useState("");
  useEffect(() => {
    if (!target || !spotTargets.some((entry) => entry.id === target)) {
      setTarget(spotTargets[0]?.id ?? "");
    }
  }, [spotTargets, target]);

  const [data, setData] = useState<GridListResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [form, setForm] = useState<GridFormValues>(EMPTY_GRID_FORM);
  const [touched, setTouched] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [filter, setFilter] = useState<GridFilter>("live");
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [alerts, setAlerts] = useState<GridAlertsByStrategy>({});
  const [detailNonce, setDetailNonce] = useState(0);
  const [market, setMarket] = useState<GridMarketSnapshot>(EMPTY_GRID_MARKET);
  const [indicators, setIndicators] = useState<ChartIndicatorKey[]>(readStoredChartIndicators);
  const marketBarsRef = useRef(new BarStore());
  const marketHistoryReadyRef = useRef(false);
  const marketIntervalRef = useRef(interval);
  marketIntervalRef.current = interval;
  const requestSeq = useRef(0);
  const targetRef = useRef(target);
  targetRef.current = target;
  const userIdRef = useRef(userId);
  userIdRef.current = userId;
  const selectedIdRef = useRef(selectedId);
  selectedIdRef.current = selectedId;
  const refreshRunner = useRef<SingleFlight<GridRefreshContext> | null>(null);
  if (!refreshRunner.current) {
    refreshRunner.current = createSingleFlight<GridRefreshContext>(async (context) => {
      const current = () =>
        context.seq === requestSeq.current &&
        context.target === targetRef.current &&
        context.userId === userIdRef.current;
      try {
        const next = await getGrids(context.target, context.userId);
        if (current()) {
          setData(next);
          setError(null);
        }
      } catch (err) {
        if (current()) setError(errorText(err));
      } finally {
        if (current()) setLoading(false);
      }
    });
  }
  const appliedDefaults = useRef<string>("");

  useEffect(() => {
    writeStoredChartIndicators(indicators);
  }, [indicators]);

  const applyStreamSnapshot = useCallback((snapshot: GridStreamSnapshot) => {
    if (
      snapshot.target !== targetRef.current ||
      snapshot.user_id !== userIdRef.current
    ) {
      return;
    }
    setData(gridListFromSnapshot(snapshot));
    setAlerts(groupGridAlerts(snapshot.alerts ?? []));
    setError(null);
    setLoading(false);
    if (selectedIdRef.current !== null) {
      setDetailNonce((value) => value + 1);
    }
  }, []);

  const applyStreamUpdate = useCallback((update: GridStreamUpdate) => {
    if (
      update.target !== targetRef.current ||
      update.user_id !== userIdRef.current
    ) {
      return;
    }
    setData((current) =>
      current ? applyGridUpdate(current, update) : current,
    );
    setAlerts((current) =>
      applyGridAlertList(current, update.strategyId, update.alerts ?? []),
    );
    setError(null);
    if (selectedIdRef.current === update.strategyId) {
      setDetailNonce((value) => value + 1);
    }
  }, []);

  const applyStreamAlert = useCallback((alert: GridStreamAlert) => {
    if (
      alert.target !== targetRef.current ||
      alert.user_id !== userIdRef.current
    ) {
      return;
    }
    setAlerts((current) => upsertGridAlert(current, alert));
  }, []);

  const applyGridView = useCallback((updated: GridView) => {
    setData((current) =>
      current ? replaceGridInList(current, updated) : current,
    );
    setLoading(false);
    if (selectedIdRef.current === updated.strategy_id) {
      setDetailNonce((value) => value + 1);
    }
  }, []);

  const rules: GridRules | null = useMemo(() => gridRules(data?.target), [data?.target]);
  const validation = useMemo(
    () => (rules ? validateGridForm(form, rules) : { ok: false, errors: {} }),
    [form, rules],
  );
  const meta = data?.target ?? null;
  const preview = useMemo(() => gridBandPreview(form), [form]);
  const selectedDeskTarget = useMemo(
    () => spotTargets.find((entry) => entry.id === target),
    [spotTargets, target],
  );
  const feedSymbol = selectedDeskTarget ? feedSymbolForTarget(selectedDeskTarget) : target;
  const dayStats = use24hStats(feedSymbol || null);
  const gridStream = useGridStream(target, userId, ready && Boolean(target), {
    onSnapshot: applyStreamSnapshot,
    onUpdate: applyStreamUpdate,
    onAlert: applyStreamAlert,
  });

  // One list request in flight at a time; stream waves and polls that arrive
  // meanwhile collapse into at most one trailing refresh.
  const refresh = useCallback(async (reloadDetail = false) => {
    if (!target) return;
    const seq = ++requestSeq.current;
    if (reloadDetail) setDetailNonce((value) => value + 1);
    setLoading(true);
    await refreshRunner.current?.run({ target, userId, seq });
  }, [target, userId]);

  useEffect(() => {
    setData(null);
    setError(null);
    setLoading(false);
    setForm(EMPTY_GRID_FORM);
    setTouched(false);
    setFilter("live");
    setSelectedId(null);
    setAlerts({});
    appliedDefaults.current = "";
  }, [ready, target, userId]);

  // A GRID_SNAPSHOT / update backfill is the primary read path. REST is a
  // disconnected fallback and a slow reconciliation read while the socket is
  // live; writes use their own bounded HTTP responses.
  useEffect(() => {
    if (!ready || !target) return;
    let interval: number | undefined;
    const delay = gridStream.ready ? 60_000 : 1_500;
    const intervalMs = gridStream.ready ? 60_000 : 5_000;
    const timer = window.setTimeout(() => {
      void refresh();
      interval = window.setInterval(() => void refresh(), intervalMs);
    }, delay);
    return () => {
      window.clearTimeout(timer);
      if (interval !== undefined) window.clearInterval(interval);
    };
  }, [ready, target, userId, refresh, gridStream.ready]);

  useEffect(() => {
    if (
      selectedId !== null &&
      data &&
      !data.grids.some((grid) => grid.strategy_id === selectedId)
    ) {
      setSelectedId(null);
    }
  }, [data, selectedId]);

  // Seed the form with the target's book-derived suggestions once per target.
  useEffect(() => {
    if (!meta) return;
    const key = `${userId}:${meta.target}`;
    if (appliedDefaults.current === key) return;
    appliedDefaults.current = key;
    setForm((current) => {
      const untouched =
        !current.lowerPrice &&
        !current.upperPrice &&
        !current.referencePrice &&
        !current.quantityPerGrid;
      return untouched ? defaultsForTarget(meta) : current;
    });
  }, [meta, userId]);

  // Selected-interval history for the active spot target, matching the spot
  // chart's `/md/klines?interval=...&limit=500` path. The panel falls back to
  // the range ladder preview when history is unavailable. History seeds the
  // shared BarStore; the live trade feed folds into every interval so the open
  // candle updates immediately, with the REST poll reconciling older windows.
  useEffect(() => {
    marketBarsRef.current.reset();
    marketHistoryReadyRef.current = false;
    if (!feedSymbol) {
      setMarket(EMPTY_GRID_MARKET);
      return;
    }
    let cancelled = false;
    let controller: AbortController | null = null;
    const load = async () => {
      controller?.abort();
      controller = new AbortController();
      try {
        const response = await fetch(
          `/md/klines?symbol=${encodeURIComponent(feedSymbol)}&interval=${encodeURIComponent(interval)}&limit=${GRID_MARKET_BAR_LIMIT}`,
          { signal: controller.signal },
        );
        if (!response.ok) return;
        const rows = (await response.json()) as unknown;
        if (cancelled) return;
        const snapshot = parseGridKlines(rows);
        marketBarsRef.current.applyHistoryBars(interval, snapshot.bars);
        marketHistoryReadyRef.current = snapshot.bars.length > 0;
        const bars = marketBarsRef.current.series(interval);
        setMarket((current) => gridMarketSnapshotFromBars(bars, current.stats));
      } catch {
        // History may be disabled during startup; keep the live chart or
        // ladder fallback.
      }
    };
    setMarket(EMPTY_GRID_MARKET);
    void load();
    const timer = window.setInterval(() => void load(), 60_000);
    return () => {
      cancelled = true;
      controller?.abort();
      window.clearInterval(timer);
    };
  }, [feedSymbol, interval]);

  // Subscribe the selected grid target to the same live feed as the spot
  // terminal. A replayed snapshot trade must not double-count volume once
  // history has seeded the store, mirroring the terminal BarStore contract.
  useEffect(() => {
    if (!feedSymbol) return;
    return subscribeFeed(feedSymbol, ["trade"], (data) => {
      if (String(data.e ?? "") !== "trade" || String(data.s ?? "") !== feedSymbol) {
        return;
      }
      if (data.snapshot === true && marketHistoryReadyRef.current) return;
      const ts = Number(data.T ?? data.E ?? 0);
      const price = Number(data.p);
      const qty = Number(data.q);
      if (!Number.isFinite(ts) || ts <= 0 || !Number.isFinite(price) || price <= 0) {
        return;
      }
      marketBarsRef.current.addTrade(ts, price, Number.isFinite(qty) && qty > 0 ? qty : 0);
      const bars = marketBarsRef.current.series(marketIntervalRef.current);
      setMarket((current) => gridMarketSnapshotFromBars(bars, current.stats));
    });
  }, [feedSymbol, subscribeFeed]);

  const setField = (field: keyof GridFormValues, value: string) => {
    setForm((current) => ({ ...current, [field]: value }));
  };

  const onChartRangeChange = useCallback((edge: "lower" | "upper", text: string) => {
    setTouched(true);
    setForm((current) => ({
      ...current,
      [edge === "lower" ? "lowerPrice" : "upperPrice"]: text,
    }));
  }, []);

  const applyDefaults = () => {
    if (!meta) return;
    setForm(defaultsForTarget(meta));
    setTouched(false);
  };

  const onCreate = async () => {
    setTouched(true);
    if (!rules || !validation.ok || !target) return;
    setBusy("create");
    setError(null);
    try {
      await createGrid(buildGridCreateBody(target, userId, form));
      await refresh(true);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const onEnablePolicy = async () => {
    setBusy("policy");
    setError(null);
    try {
      await setGridPolicy(target, userId, true);
      await refresh(true);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const chartLines = useMemo<GridChartLine[]>(() => {
    const lines: GridChartLine[] = [];
    if (preview) {
      lines.push({
        price: preview.lower,
        color: "#f0b90b",
        title: "Lower",
        axisLabelVisible: true,
        width: 2,
      });
      lines.push({
        price: preview.upper,
        color: "#f0b90b",
        title: "Upper",
        axisLabelVisible: true,
        width: 2,
      });
      if (preview.reference !== null) {
        lines.push({
          price: preview.reference,
          color: "#4aa3ff",
          title: "Ref",
          axisLabelVisible: true,
          dashed: true,
        });
      }
      for (const level of preview.levels) {
        lines.push({ price: level, color: "rgba(240, 185, 11, 0.25)", dotted: true });
      }
    }
    const tp = Number(form.takeProfitPrice.trim());
    if (form.takeProfitPrice.trim() && Number.isFinite(tp) && tp > 0) {
      lines.push({ price: tp, color: "#0ecb81", title: "TP", dashed: true, axisLabelVisible: true });
    }
    const sl = Number(form.stopLossPrice.trim());
    if (form.stopLossPrice.trim() && Number.isFinite(sl) && sl > 0) {
      lines.push({ price: sl, color: "#f6465d", title: "SL", dashed: true, axisLabelVisible: true });
    }
    return lines;
  }, [preview, form.takeProfitPrice, form.stopLossPrice]);

  const chartRange = useMemo<GridChartRange | null>(() => {
    if (!preview || !rules) return null;
    return {
      lower: preview.lower,
      upper: preview.upper,
      tick: rules.priceTick,
      decimals: rules.priceDecimals,
    };
  }, [preview, rules]);

  const policyEnabled = data?.policy.enabled ?? false;
  const selectedLabel = spotTargets.find((entry) => entry.id === target)?.label || target || "—";
  const displaySymbol = meta?.display_symbol ?? selectedLabel;
  const baseAsset = meta?.base_asset ?? "base";
  const quoteAsset = meta?.quote_asset ?? "quote";
  const priceDecimals = meta?.price_decimals ?? 2;
  const marketStats = gridMarketStatsFromDay(market.stats, dayStats);
  const marketPrice = marketStats.lastPrice;
  const marketPriceText =
    marketPrice !== null && Number.isFinite(marketPrice)
      ? formatGridPrice(marketPrice, priceDecimals)
      : meta?.suggested_reference
        ? formatAmount(meta.suggested_reference)
        : "—";
  const changePct = marketStats.changePct;
  const changeTone =
    changePct === null ? "" : changePct >= 0 ? "buy" : "sell";
  const sliderCount = (() => {
    const parsed = Number(form.gridCount.trim());
    if (!Number.isInteger(parsed)) return 8;
    return Math.max(1, Math.min(GRID_MAX_GRID_COUNT, parsed));
  })();
  const grids = data?.grids ?? [];
  const liveCount = grids.filter((grid) => gridIsLiveStatus(grid.status)).length;
  const historyCount = grids.length - liveCount;
  const visibleGrids = grids.filter((grid) => {
    if (filter === "all") return true;
    return filter === "live" ? gridIsLiveStatus(grid.status) : !gridIsLiveStatus(grid.status);
  });
  const selectedGrid =
    selectedId !== null ? grids.find((grid) => grid.strategy_id === selectedId) ?? null : null;
  const profitText =
    preview?.profitPerGridQuote !== null && preview?.profitPerGridQuote !== undefined
      ? `${formatGridPrice(preview.profitPerGridQuote, Math.min(6, Math.max(2, priceDecimals)))} ${quoteAsset}`
      : "—";
  const profitTone =
    preview?.profitPerGridQuote !== null && preview?.profitPerGridQuote !== undefined
      ? preview.profitPerGridQuote >= 0
        ? "buy"
        : "sell"
      : "";

  return (
    <main className="wallet-page grid-page" id="terminal-main">
      <section className="grid-hero" aria-label="Spot grid overview">
        <div className="grid-hero-copy">
          <div className="grid-hero-kicker">
            Trading Bots <span aria-hidden="true">·</span> Spot Grid
          </div>
          <h1>Spot Grid Bot</h1>
          <p>
            Buy low and sell high across an arithmetic price ladder on an isolated strategy
            account.{" "}
            {meta
              ? `${meta.display_symbol} · tick ${meta.price_tick} · lot ${meta.quantity_step}`
              : "Select a spot market to load its tick/lot rules and live-book suggestions."}
          </p>
        </div>
        <div className="grid-hero-controls">
          {spotTargets.length > 0 ? (
            <label className="grid-market-select">
              <span>Market</span>
              <select
                value={target}
                onChange={(event) => setTarget(event.target.value)}
                aria-label="Grid target"
              >
                {spotTargets.map((entry) => (
                  <option key={entry.id} value={entry.id}>
                    {entry.label || entry.id}
                  </option>
                ))}
              </select>
            </label>
          ) : null}
          <div className="grid-hero-status">
            {data ? (
              <span className={`grid-chip ${policyEnabled ? "good" : "warn"}`}>
                <i aria-hidden="true" />
                {policyEnabled ? "Policy enabled" : "Policy disabled"}
              </span>
            ) : null}
            <span
              className={`grid-chip ${gridStream.ready ? "good" : "warn"}`}
              title="Dedicated GRID_SNAPSHOT/GRID_UPDATE/GRID_ALERT stream with cursor backfill and RESYNC; REST polling is the fallback"
            >
              <i aria-hidden="true" />
              {gridStream.ready
                ? "Live grid stream"
                : gridStream.connected
                  ? "Connecting grid stream…"
                  : "Polling fallback"}
            </span>
            <button
              type="button"
              className="grid-ghost-btn"
              disabled={!target || loading}
              onClick={() => void refresh(true)}
            >
              {loading ? "Refreshing…" : "Refresh"}
            </button>
          </div>
        </div>
      </section>

      {catalogError ? (
        <div className="warning-banner">order desk unavailable ({catalogError})</div>
      ) : null}
      {error ? (
        <div className="grid-error" role="alert">
          <span>{error}</span>
          <button type="button" className="grid-error-close" onClick={() => setError(null)}>
            Dismiss
          </button>
        </div>
      ) : null}

      {data && !policyEnabled ? (
        <div className="grid-policy-banner" role="status">
          <span>
            Grid trading is disabled on this ledger cell (replicated policy). Enable it for the
            lab to create grids.
          </span>
          <button
            type="button"
            className="grid-action-btn primary"
            disabled={busy !== null}
            onClick={() => void onEnablePolicy()}
          >
            Enable grid policy
          </button>
        </div>
      ) : null}

      <div className="grid-layout">
        <div className="grid-main-column">
          <section className="grid-panel grid-chart-panel" aria-label="Grid price range preview">
            <header className="grid-chart-head">
              <div className="grid-pair-block">
                <span className="grid-asset-orb" aria-hidden="true">
                  {baseAsset.slice(0, 1)}
                </span>
                <div>
                  <div className="grid-pair-name">
                    {displaySymbol}
                    <span className="grid-pair-badge">{botProductLabel("spot")}</span>
                  </div>
                  <div className="grid-pair-sub">
                    {meta ? `${meta.phase} · ledger target ${meta.target}` : "Waiting for target metadata"}
                  </div>
                </div>
              </div>
              <div className="grid-price-block">
                <strong className={changeTone}>{marketPriceText}</strong>
                <span>{quoteAsset}</span>
              </div>
              <div className="grid-chart-stats">
                <div>
                  <span>24h change</span>
                  <strong className={changeTone}>
                    {changePct !== null
                      ? `${changePct >= 0 ? "+" : ""}${changePct.toFixed(2)}%`
                      : "—"}
                  </strong>
                </div>
                <div>
                  <span>24h high</span>
                  <strong>
                    {marketStats.high !== null
                      ? formatGridPrice(marketStats.high, priceDecimals)
                      : "—"}
                  </strong>
                </div>
                <div>
                  <span>24h low</span>
                  <strong>
                    {marketStats.low !== null
                      ? formatGridPrice(marketStats.low, priceDecimals)
                      : "—"}
                  </strong>
                </div>
              </div>
            </header>

            <div className="grid-chart-toolbar">
              <ChartIndicatorControls
                indicators={indicators}
                onChange={setIndicators}
              />
              <ChartIntervalToggle
                interval={interval}
                onChange={setInterval_}
                idPrefix="grid-chart"
              />
            </div>

            <div
              className="grid-chart-stage"
              id="grid-chart-region"
              role="region"
              aria-label={`${displaySymbol} ${chartIntervalLabel(interval)} candlestick chart`}
            >
              {market.bars.length > 0 ? (
                <GridPriceChart
                  bars={market.bars}
                  interval={interval}
                  indicators={indicators}
                  priceTick={meta?.price_tick}
                  priceDecimals={meta?.price_decimals}
                  lines={chartLines}
                  range={chartRange}
                  onRangeChange={onChartRangeChange}
                />
              ) : (
                <GridRangeFallback preview={preview} decimals={priceDecimals} quoteAsset={quoteAsset} />
              )}
              <span className="grid-chart-tag">
                {market.bars.length > 0
                  ? `${chartIntervalLabel(interval)} · drag Lower/Upper to adjust range`
                  : "Range preview"}
              </span>
            </div>

            <div className="grid-chart-summary">
              <div>
                <span>Lower bound</span>
                <strong>{preview ? formatGridPrice(preview.lower, priceDecimals) : "—"}</strong>
              </div>
              <div>
                <span>Upper bound</span>
                <strong>{preview ? formatGridPrice(preview.upper, priceDecimals) : "—"}</strong>
              </div>
              <div>
                <span>Grid interval</span>
                <strong>{preview ? formatGridPrice(preview.interval, priceDecimals) : "—"}</strong>
              </div>
              <div>
                <span>Indicative profit / grid</span>
                <strong className={profitTone}>{profitText}</strong>
              </div>
            </div>
          </section>

          <section className="grid-panel grid-bots-panel" aria-label="Grid strategies">
            <header className="grid-bots-head">
              <div>
                <span className="grid-panel-kicker">Portfolio</span>
                <h2>My Grids</h2>
              </div>
              <div className="grid-filter-tabs" role="tablist" aria-label="Grid status filter">
                {(
                  [
                    ["all", "All", grids.length],
                    ["live", "Live", liveCount],
                    ["history", "History", historyCount],
                  ] as const
                ).map(([value, label, count]) => (
                  <button
                    key={value}
                    type="button"
                    role="tab"
                    aria-selected={filter === value}
                    className={filter === value ? "active" : ""}
                    onClick={() => setFilter(value)}
                  >
                    {label} <span>{count}</span>
                  </button>
                ))}
              </div>
            </header>

            {!ready ? (
              <p className="grid-empty-copy">Waiting for the order-desk catalog…</p>
            ) : !data ? (
              <p className="grid-empty-copy">
                {loading || gridStream.connected
                  ? "Loading live grid stream…"
                  : "No grid data yet."}
              </p>
            ) : visibleGrids.length === 0 ? (
              <BotEmptyState
                title={
                  grids.length === 0
                    ? `No grids for user ${userId} on ${selectedLabel}`
                    : "No grids in this filter"
                }
                detail={
                  grids.length === 0
                    ? "Create a grid from the ticket to start a strategy account on this market."
                    : "Switch the filter to view your other strategies."
                }
              />
            ) : (
              <div className="grid-list">
                {visibleGrids.map((grid) => (
                  <GridCard
                    key={grid.strategy_id}
                    grid={grid}
                    target={target}
                    priceDecimals={priceDecimals}
                    userId={userId}
                    busy={busy}
                    selected={selectedId === grid.strategy_id}
                    alerts={alerts[grid.strategy_id] ?? []}
                    onToggleDetail={() =>
                      setSelectedId((current) =>
                        current === grid.strategy_id ? null : grid.strategy_id,
                      )
                    }
                    onGridUpdated={applyGridView}
                    onError={setError}
                  />
                ))}
              </div>
            )}
            {selectedGrid ? (
              <GridDetailPanel
                key={selectedGrid.strategy_id}
                grid={selectedGrid}
                target={target}
                userId={userId}
                priceDecimals={priceDecimals}
                baseAsset={baseAsset}
                quoteAsset={quoteAsset}
                rules={rules}
                refreshNonce={detailNonce}
                alerts={alerts[selectedGrid.strategy_id] ?? []}
                onClose={() => setSelectedId(null)}
                onGridUpdated={applyGridView}
              />
            ) : null}
          </section>
        </div>

        <aside className="grid-panel grid-ticket" aria-label="Create spot grid">
          <header className="grid-ticket-head">
            <div>
              <span className="grid-panel-kicker">Manual</span>
              <h2>Spot Grid</h2>
            </div>
            <span className="grid-ticket-mode">Arithmetic</span>
          </header>

          <div className="grid-form-section">
            <div className="grid-step-title">
              <span className="grid-step-no">1</span>
              <h3>Price Range</h3>
              <button
                type="button"
                className="grid-auto-btn"
                onClick={applyDefaults}
                disabled={!meta}
                title="Load the suggestion derived from the live book"
              >
                Auto fill
              </button>
            </div>
            <div className="grid-price-inputs">
              <label className="grid-field">
                <span>Lower</span>
                <div className="grid-input-wrap">
                  <input
                    value={form.lowerPrice}
                    onChange={(event) => setField("lowerPrice", event.target.value)}
                    inputMode="decimal"
                    placeholder={meta?.suggested_lower ?? "0"}
                    aria-label="Lower price"
                  />
                  <em>{quoteAsset}</em>
                </div>
                {touched && validation.errors.lowerPrice ? (
                  <span className="grid-field-error">{validation.errors.lowerPrice}</span>
                ) : null}
              </label>
              <span className="grid-range-dash" aria-hidden="true">
                –
              </span>
              <label className="grid-field">
                <span>Upper</span>
                <div className="grid-input-wrap">
                  <input
                    value={form.upperPrice}
                    onChange={(event) => setField("upperPrice", event.target.value)}
                    inputMode="decimal"
                    placeholder={meta?.suggested_upper ?? "0"}
                    aria-label="Upper price"
                  />
                  <em>{quoteAsset}</em>
                </div>
                {touched && validation.errors.upperPrice ? (
                  <span className="grid-field-error">{validation.errors.upperPrice}</span>
                ) : null}
              </label>
            </div>
            <label className="grid-field">
              <span>
                Reference price <small>Initial activation reference</small>
              </span>
              <div className="grid-input-wrap">
                <input
                  value={form.referencePrice}
                  onChange={(event) => setField("referencePrice", event.target.value)}
                  inputMode="decimal"
                  placeholder={meta?.suggested_reference ?? "current market"}
                  aria-label="Reference price"
                />
                <em>{quoteAsset}</em>
              </div>
              {touched && validation.errors.referencePrice ? (
                <span className="grid-field-error">{validation.errors.referencePrice}</span>
              ) : null}
            </label>
          </div>

          <div className="grid-form-section">
            <div className="grid-step-title">
              <span className="grid-step-no">2</span>
              <h3>
                Number of Grids <small>1–{GRID_MAX_GRID_COUNT}</small>
              </h3>
            </div>
            <label className="grid-field">
              <span className="sr-only">Grid count</span>
              <div className="grid-count-control">
                <input
                  value={form.gridCount}
                  onChange={(event) => setField("gridCount", event.target.value)}
                  inputMode="numeric"
                  aria-label="Grid count"
                />
                <span className="grid-mode-pill">Arithmetic</span>
              </div>
              <input
                type="range"
                className="grid-count-slider"
                min={1}
                max={GRID_MAX_GRID_COUNT}
                value={sliderCount}
                onChange={(event) => setField("gridCount", event.target.value)}
                aria-label="Grid count slider"
              />
              {touched && validation.errors.gridCount ? (
                <span className="grid-field-error">{validation.errors.gridCount}</span>
              ) : null}
            </label>
            <div className="grid-profit-line">
              <span title="Indicative only: one grid interval at reference, net of the 2 bps spot fee buffer">
                Profit/Grid <small>(est., fees deducted)</small>
              </span>
              <strong className={profitTone}>{profitText}</strong>
            </div>
          </div>

          <div className="grid-form-section">
            <div className="grid-step-title">
              <span className="grid-step-no">3</span>
              <h3>Order Size</h3>
            </div>
            <label className="grid-field">
              <span>Quantity per grid</span>
              <div className="grid-input-wrap">
                <input
                  value={form.quantityPerGrid}
                  onChange={(event) => setField("quantityPerGrid", event.target.value)}
                  inputMode="decimal"
                  placeholder={meta?.suggested_quantity ?? `step ${meta?.quantity_step ?? ""}`}
                  aria-label="Quantity per grid"
                />
                <em>{baseAsset}</em>
              </div>
              {touched && validation.errors.quantityPerGrid ? (
                <span className="grid-field-error">{validation.errors.quantityPerGrid}</span>
              ) : null}
            </label>
            <div className="grid-ticket-hints">
              <div>
                <span>Per-grid order at reference</span>
                <strong>
                  {preview?.perGridNotional && preview.perGridNotional !== "0"
                    ? `${formatAmountCompact(preview.perGridNotional, 6)} ${quoteAsset}`
                    : "—"}
                </strong>
              </div>
              <div>
                <span>Funding source</span>
                <strong>Parent spot account</strong>
              </div>
              <div>
                <span>Fee buffer</span>
                <strong>2 bps</strong>
              </div>
            </div>
          </div>

          <details className="grid-advanced">
            <summary>
              <span>Advanced (Optional)</span>
              <span aria-hidden="true">▾</span>
            </summary>
            <div className="grid-advanced-body">
              <div className="grid-two-col">
                <label className="grid-field">
                  <span>Take profit</span>
                  <div className="grid-input-wrap">
                    <input
                      value={form.takeProfitPrice}
                      onChange={(event) => setField("takeProfitPrice", event.target.value)}
                      inputMode="decimal"
                      placeholder="optional"
                      aria-label="Take profit"
                    />
                    <em>{quoteAsset}</em>
                  </div>
                  {touched && validation.errors.takeProfitPrice ? (
                    <span className="grid-field-error">{validation.errors.takeProfitPrice}</span>
                  ) : null}
                </label>
                <label className="grid-field">
                  <span>Stop loss</span>
                  <div className="grid-input-wrap">
                    <input
                      value={form.stopLossPrice}
                      onChange={(event) => setField("stopLossPrice", event.target.value)}
                      inputMode="decimal"
                      placeholder="optional"
                      aria-label="Stop loss"
                    />
                    <em>{quoteAsset}</em>
                  </div>
                  {touched && validation.errors.stopLossPrice ? (
                    <span className="grid-field-error">{validation.errors.stopLossPrice}</span>
                  ) : null}
                </label>
              </div>
              <label className="grid-field">
                <span>When price leaves the range</span>
                <select
                  value={form.rangeAction}
                  onChange={(event) =>
                    setField("rangeAction", event.target.value as GridFormValues["rangeAction"])
                  }
                  aria-label="Range exit action"
                >
                  <option value="pause">Pause grid</option>
                  <option value="close">Close grid</option>
                </select>
              </label>
            </div>
          </details>

          <div className="grid-ticket-actions">
            <button
              type="button"
              className="grid-create-btn"
              disabled={busy !== null || !target || !ready || !rules || (touched && !validation.ok)}
              onClick={() => void onCreate()}
            >
              {busy === "create" ? "Creating grid…" : "Create Grid"}
            </button>
            <p className="grid-ticket-footnote">
              {meta
                ? `Arithmetic ladder · target ${meta.target} · ${baseAsset}/${quoteAsset} · exact tick/lot validation on the ledger`
                : "Select a spot target to enable creation."}
            </p>
          </div>
        </aside>
      </div>
    </main>
  );
}
