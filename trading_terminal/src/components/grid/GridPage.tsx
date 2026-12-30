// Spot grid MVP workspace.
//
// Grids run on existing spot targets (GBP/USD, SPYI/USD, ...). The BFF returns
// the target's actual tick/lot rules and suggested band/reference derived from
// the live book. Child orders are ledger intents that dispatch to the target's
// matching engine; fill-driven replenishment is not wired yet.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  EMPTY_GRID_FORM,
  buildGridCreateBody,
  canRunGridAction,
  createGrid,
  defaultsForTarget,
  getGrids,
  gridRules,
  gridStatusLabel,
  gridStatusTone,
  runGridAction,
  setGridPolicy,
  transferGridFunds,
  validateGridForm,
  type GridAction,
  type GridFormValues,
  type GridFundsDirection,
  type GridListResponse,
  type GridRules,
  type GridView,
} from "../../lib/grid";
import { formatAmount } from "../../lib/format";
import { formatLocalDateTime } from "../../lib/time";
import type { DeskTarget } from "../../lib/types";

interface Props {
  targets: DeskTarget[];
  ready: boolean;
  catalogError?: string | null;
  userId: number;
}

function errorText(error: unknown): string {
  if (error instanceof Error && error.message) return error.message;
  return "request failed";
}

function statusClass(status: string): string {
  const tone = gridStatusTone(status);
  if (tone === "good") return "grid-pill good";
  if (tone === "warn") return "grid-pill warn";
  if (tone === "bad") return "grid-pill bad";
  return "grid-pill";
}

function GridCard({
  grid,
  target,
  userId,
  busy,
  onChanged,
  onError,
}: {
  grid: GridView;
  target: string;
  userId: number;
  busy: string | null;
  onChanged: () => Promise<void>;
  onError: (message: string | null) => void;
}) {
  const assets = grid.funds.map((fund) => fund.asset);
  const [direction, setDirection] = useState<GridFundsDirection>("add");
  const [asset, setAsset] = useState(grid.quote_asset || assets[0] || "");
  const [amount, setAmount] = useState("");
  const [localBusy, setLocalBusy] = useState(false);
  const effectiveAsset = assets.includes(asset) ? asset : assets[0] ?? "";

  const runAction = async (action: GridAction) => {
    setLocalBusy(true);
    onError(null);
    try {
      await runGridAction(target, userId, grid.strategy_id, action);
      await onChanged();
    } catch (error) {
      onError(errorText(error));
    } finally {
      setLocalBusy(false);
    }
  };

  const runTransfer = async () => {
    setLocalBusy(true);
    onError(null);
    try {
      await transferGridFunds(target, userId, grid.strategy_id, direction, effectiveAsset, amount);
      await onChanged();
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
    <article className="grid-card" data-strategy-id={grid.strategy_id}>
      <header className="grid-card-head">
        <div>
          <h3>
            {grid.symbol} · {grid.mode} grid #{grid.strategy_id}
          </h3>
          <p className="muted small">
            {grid.spacing} · {grid.grid_count} levels · {formatAmount(grid.quantity_per_grid)}{" "}
            {grid.base_asset}/level · {formatAmount(grid.lower_price)} –{" "}
            {formatAmount(grid.upper_price)} · ref{" "}
            {grid.reference_price ? formatAmount(grid.reference_price) : "—"}
          </p>
        </div>
        <span className={statusClass(grid.status)}>
          {gridStatusLabel(grid.status)} · rev {grid.revision}
        </span>
      </header>

      <div className="grid-card-meta muted small">
        <span>Working children: {grid.working_children}</span>
        <span>
          {grid.base_asset}/{grid.quote_asset}
        </span>
        {grid.take_profit_price ? <span>TP {formatAmount(grid.take_profit_price)}</span> : null}
        {grid.stop_loss_price ? <span>SL {formatAmount(grid.stop_loss_price)}</span> : null}
        {grid.stop_reason ? <span>Reason: {grid.stop_reason}</span> : null}
        <span>Created {formatLocalDateTime(grid.created_ts_ms)}</span>
      </div>

      <table className="grid-funds">
        <thead>
          <tr>
            <th>Asset</th>
            <th className="num">Available</th>
            <th className="num">Held (children)</th>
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

      <div className="grid-actions">
        {actions.map(({ action, label }) => (
          <button
            key={action}
            type="button"
            className="chip-button"
            disabled={localBusy || busy !== null || !canRunGridAction(grid.status, action)}
            onClick={() => void runAction(action)}
          >
            {label}
          </button>
        ))}
      </div>

      <div className="grid-transfer">
        <select
          value={direction}
          onChange={(event) => setDirection(event.target.value as GridFundsDirection)}
          aria-label="Funds direction"
        >
          <option value="add">Add funds</option>
          <option value="take">Take funds</option>
        </select>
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
          placeholder="amount"
          aria-label="Amount"
        />
        <button
          type="button"
          className="chip-button primary"
          disabled={localBusy || busy !== null || !amount.trim() || !effectiveAsset}
          onClick={() => void runTransfer()}
        >
          {direction === "add" ? "Add" : "Take"}
        </button>
      </div>
    </article>
  );
}

export function GridPage({ targets, ready, catalogError, userId }: Props) {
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
  const requestSeq = useRef(0);
  const appliedDefaults = useRef<string>("");

  const rules: GridRules | null = useMemo(() => gridRules(data?.target), [data?.target]);
  const validation = useMemo(
    () => (rules ? validateGridForm(form, rules) : { ok: false, errors: {} }),
    [form, rules],
  );

  const refresh = useCallback(async () => {
    if (!target) return;
    const seq = ++requestSeq.current;
    setLoading(true);
    try {
      const next = await getGrids(target, userId);
      if (seq === requestSeq.current) {
        setData(next);
        setError(null);
      }
    } catch (err) {
      if (seq === requestSeq.current) setError(errorText(err));
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, [target, userId]);

  useEffect(() => {
    setData(null);
    setError(null);
    setForm(EMPTY_GRID_FORM);
    setTouched(false);
    appliedDefaults.current = "";
    if (!ready || !target) return;
    void refresh();
    const timer = window.setInterval(() => void refresh(), 5000);
    return () => window.clearInterval(timer);
  }, [ready, target, userId, refresh]);

  // Seed the form with the target's book-derived suggestions once per target.
  useEffect(() => {
    const meta = data?.target;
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
  }, [data?.target, userId]);

  const setField = (field: keyof GridFormValues, value: string) => {
    setForm((current) => ({ ...current, [field]: value }));
  };

  const onCreate = async () => {
    setTouched(true);
    if (!rules || !validation.ok || !target) return;
    setBusy("create");
    setError(null);
    try {
      await createGrid(buildGridCreateBody(target, userId, form));
      await refresh();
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
      await refresh();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(null);
    }
  };

  const policyEnabled = data?.policy.enabled ?? false;
  const meta = data?.target ?? null;
  const selectedLabel = spotTargets.find((entry) => entry.id === target)?.label || target || "—";

  return (
    <main className="wallet-page grid-page" id="terminal-main">
      <div className="wallet-page-head">
        <div>
          <h1>Spot Grid</h1>
          <p>
            {meta
              ? `${meta.display_symbol} · tick ${meta.price_tick} · lot ${meta.quantity_step} · ledger-side MVP (children dispatch to the book; fill replenishment pending)`
              : "Select a spot target to load its tick/lot rules and market suggestions"}
          </p>
        </div>
        <div className="wallet-updated">
          {spotTargets.length > 0 ? (
            <label className="small muted">
              Spot target{" "}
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
          <button
            type="button"
            className="chip-button"
            disabled={!target || loading}
            onClick={() => void refresh()}
          >
            {loading ? "Refreshing…" : "Refresh"}
          </button>
        </div>
      </div>

      {catalogError ? (
        <div className="warning-banner">order desk unavailable ({catalogError})</div>
      ) : null}
      {error ? (
        <div className="grid-error" role="alert">
          {error}
        </div>
      ) : null}

      {data && !policyEnabled ? (
        <div className="grid-policy-banner" role="status">
          Grid trading is disabled on this ledger cell (replicated policy). Enable it for the lab
          to create grids.
          <button
            type="button"
            className="chip-button primary"
            disabled={busy !== null}
            onClick={() => void onEnablePolicy()}
          >
            Enable grid policy
          </button>
        </div>
      ) : null}

      <section className="grid-create" aria-label="Create spot grid">
        <h2>
          New grid · {meta?.display_symbol ?? selectedLabel}
          {meta ? ` · ${meta.phase}` : ""}
        </h2>
        <div className="grid-form-row">
          <label>
            Lower
            <input
              value={form.lowerPrice}
              onChange={(event) => setField("lowerPrice", event.target.value)}
              inputMode="decimal"
              placeholder={meta ? `tick ${meta.price_tick}` : ""}
            />
            {touched && validation.errors.lowerPrice ? (
              <span className="grid-field-error">{validation.errors.lowerPrice}</span>
            ) : null}
          </label>
          <label>
            Upper
            <input
              value={form.upperPrice}
              onChange={(event) => setField("upperPrice", event.target.value)}
              inputMode="decimal"
              placeholder={meta ? `tick ${meta.price_tick}` : ""}
            />
            {touched && validation.errors.upperPrice ? (
              <span className="grid-field-error">{validation.errors.upperPrice}</span>
            ) : null}
          </label>
          <label>
            Grid count
            <input
              value={form.gridCount}
              onChange={(event) => setField("gridCount", event.target.value)}
              inputMode="numeric"
            />
            {touched && validation.errors.gridCount ? (
              <span className="grid-field-error">{validation.errors.gridCount}</span>
            ) : null}
          </label>
          <label>
            Quantity ({meta?.base_asset ?? "base"}/level)
            <input
              value={form.quantityPerGrid}
              onChange={(event) => setField("quantityPerGrid", event.target.value)}
              inputMode="decimal"
              placeholder={meta ? `step ${meta.quantity_step}` : ""}
            />
            {touched && validation.errors.quantityPerGrid ? (
              <span className="grid-field-error">{validation.errors.quantityPerGrid}</span>
            ) : null}
          </label>
          <label>
            Reference
            <input
              value={form.referencePrice}
              onChange={(event) => setField("referencePrice", event.target.value)}
              inputMode="decimal"
            />
            {touched && validation.errors.referencePrice ? (
              <span className="grid-field-error">{validation.errors.referencePrice}</span>
            ) : null}
          </label>
          <label>
            Take profit (optional)
            <input
              value={form.takeProfitPrice}
              onChange={(event) => setField("takeProfitPrice", event.target.value)}
              inputMode="decimal"
            />
            {touched && validation.errors.takeProfitPrice ? (
              <span className="grid-field-error">{validation.errors.takeProfitPrice}</span>
            ) : null}
          </label>
          <label>
            Stop loss (optional)
            <input
              value={form.stopLossPrice}
              onChange={(event) => setField("stopLossPrice", event.target.value)}
              inputMode="decimal"
            />
            {touched && validation.errors.stopLossPrice ? (
              <span className="grid-field-error">{validation.errors.stopLossPrice}</span>
            ) : null}
          </label>
          <label>
            Range exit
            <select
              value={form.rangeAction}
              onChange={(event) => setField("rangeAction", event.target.value)}
            >
              <option value="pause">Pause</option>
              <option value="close">Close</option>
            </select>
          </label>
        </div>
        <div className="grid-form-actions">
          <button
            type="button"
            className="chip-button primary"
            disabled={busy !== null || !target || !ready || !rules || (touched && !validation.ok)}
            onClick={() => void onCreate()}
          >
            {busy === "create" ? "Creating…" : "Create grid"}
          </button>
          <span className="muted small">
            {meta
              ? `Arithmetic spacing · 2 bps fee buffer · ${meta.base_asset} / ${meta.quote_asset} · ledger target ${meta.target}`
              : ""}
          </span>
        </div>
      </section>

      <section aria-label="Grid strategies">
        {!ready ? (
          <p className="muted">Waiting for the order-desk catalog…</p>
        ) : !data ? (
          <p className="muted">{loading ? "Loading grids…" : "No grid data yet."}</p>
        ) : data.grids.length === 0 ? (
          <p className="muted">
            No grids for user {userId} on {selectedLabel}. Create one above; the user's parent
            spot account needs free {meta?.base_asset ?? "base"}/{meta?.quote_asset ?? "quote"}.
          </p>
        ) : (
          <div className="grid-list">
            {data.grids.map((grid) => (
              <GridCard
                key={grid.strategy_id}
                grid={grid}
                target={target}
                userId={userId}
                busy={busy}
                onChanged={refresh}
                onError={setError}
              />
            ))}
          </div>
        )}
      </section>
    </main>
  );
}
