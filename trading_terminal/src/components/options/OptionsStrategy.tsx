// Options strategy builder: presets and manually assembled multi-leg payoff
// analysis. Atomic combo orders do not exist in V1, so a leg can be sent to the
// ordinary single-leg ticket from here.

import { useEffect, useMemo, useRef, useState } from "react";
import type { OptionChainRow, OptionSide } from "../../lib/options";
import {
  STRATEGY_PRESETS,
  buildPresetLegs,
  optionLegFromRow,
  summarizeStrategy,
  type OptionStrategyPreset,
  type StrategyLeg,
} from "../../lib/optionsStrategy";
import {
  expiryTabLabel,
  fixed,
  percent,
  usd,
} from "../../lib/optionFormat";
import { OptionsIvSurface } from "./OptionsIvSurface";
import { StrategyPayoffChart } from "./StrategyPayoffChart";

interface Props {
  rows: OptionChainRow[];
  expiry: number | "all";
  underlyingPrice: number | null;
  selectedRow: OptionChainRow | null;
  selectedSide: OptionSide;
  multiplier: number;
  onTradeLeg: (row: OptionChainRow, side: OptionSide) => void;
}

function numeric(value: string): number {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : 0;
}

function money(value: number): string {
  return Number.isFinite(value) ? `$${usd(value, 0)}` : "Unlimited";
}

function nearestStrike(rows: OptionChainRow[], target: number): string {
  let best = "";
  let distance = Number.POSITIVE_INFINITY;
  for (const row of rows) {
    const strike = numeric(row.strike);
    const next = Math.abs(strike - target);
    if (next < distance) {
      distance = next;
      best = row.strike;
    }
  }
  return best;
}

function defaultTarget(rows: OptionChainRow[], underlying: number | null): number {
  if (underlying !== null && Number.isFinite(underlying) && underlying > 0) return underlying;
  const strikes = rows
    .map((row) => numeric(row.strike))
    .filter((value) => value > 0)
    .sort((left, right) => left - right);
  return strikes[Math.floor(strikes.length / 2)] ?? 0;
}

export function OptionsStrategy({
  rows,
  expiry,
  underlyingPrice,
  selectedRow,
  selectedSide,
  multiplier,
  onTradeLeg,
}: Props) {
  const [legs, setLegs] = useState<StrategyLeg[]>([]);
  const [pickRight, setPickRight] = useState<"call" | "put">("call");
  const [pickSide, setPickSide] = useState<OptionSide>("Buy");
  const [pickStrike, setPickStrike] = useState("");
  const [pickQuantity, setPickQuantity] = useState("1");
  const [notice, setNotice] = useState<string | null>(null);
  const centered = useRef(false);

  const expiries = useMemo(
    () => [...new Set(rows.map((row) => row.expiryTs))].sort((left, right) => left - right),
    [rows],
  );
  const expiryForLegs = expiry === "all" ? expiries[0] ?? null : expiry;
  const legRows = useMemo(
    () =>
      rows
        .filter(
          (row) =>
            row.expiryTs === expiryForLegs &&
            row.option_side === (pickRight === "call" ? "CALL" : "PUT"),
        )
        .sort((left, right) => numeric(left.strike) - numeric(right.strike)),
    [rows, expiryForLegs, pickRight],
  );

  useEffect(() => {
    if (legRows.length === 0) {
      if (pickStrike !== "") setPickStrike("");
      return;
    }
    if (!centered.current && underlyingPrice !== null && underlyingPrice > 0) {
      centered.current = true;
      setPickStrike(nearestStrike(legRows, underlyingPrice));
      return;
    }
    if (legRows.some((row) => row.strike === pickStrike)) return;
    setPickStrike(nearestStrike(legRows, defaultTarget(legRows, underlyingPrice)));
  }, [legRows, pickStrike, underlyingPrice]);

  const liveLegs = useMemo(
    () =>
      legs.map((leg) => {
        const row = rows.find((entry) => entry.contract === leg.contract);
        const mark = row ? numeric(row.mark) : 0;
        return mark > 0 ? { ...leg, premium: mark } : leg;
      }),
    [legs, rows],
  );
  const summary = useMemo(
    () => summarizeStrategy(liveLegs, multiplier),
    [liveLegs, multiplier],
  );
  const netLabel = summary.netPremium > 0 ? "Net debit" : summary.netPremium < 0 ? "Net credit" : "Net premium";
  const netValue = Math.abs(summary.netPremium);
  const manualRow = legRows.find((row) => row.strike === pickStrike) ?? null;

  const addLeg = (row: OptionChainRow | null, side: OptionSide, quantity: string) => {
    if (!row) return;
    const parsed = Math.max(0, numeric(quantity));
    if (!(parsed > 0)) {
      setNotice("Enter a quantity above zero.");
      return;
    }
    setLegs((current) => [...current, optionLegFromRow(row, side, parsed)]);
    setNotice(null);
  };

  const applyPreset = (preset: OptionStrategyPreset) => {
    const next = buildPresetLegs(preset, rows, expiry, underlyingPrice, 1);
    if (next.length === 0) {
      setNotice("This chain does not have enough strikes for that preset.");
      return;
    }
    setLegs(next);
    setNotice(null);
  };

  const updateLeg = (index: number, patch: Partial<StrategyLeg>) => {
    setLegs((current) =>
      current.map((leg, position) => (position === index ? { ...leg, ...patch } : leg)),
    );
  };

  const removeLeg = (index: number) => {
    setLegs((current) => current.filter((_, position) => position !== index));
  };

  return (
    <div className="options-strategy-view">
      <section className="panel options-strategy-panel">
        <div className="options-chain-head">
          <div>
            <h2>Strategy builder</h2>
            <span className="muted small">
              Analyse a multi-leg payoff; execute each leg from its own ticket.
            </span>
          </div>
          <button
            type="button"
            className="ghost strategy-clear"
            disabled={legs.length === 0}
            onClick={() => setLegs([])}
          >
            Clear
          </button>
        </div>

        <div className="strategy-presets" role="group" aria-label="Strategy presets">
          {STRATEGY_PRESETS.map((preset) => (
            <button
              key={preset.id}
              type="button"
              title={preset.hint}
              onClick={() => applyPreset(preset.id)}
            >
              {preset.label}
            </button>
          ))}
        </div>

        <div className="strategy-picker">
          <div className="strategy-picker-head">
            <span className="muted small">
              {expiryForLegs
                ? `${expiry === "all" ? "Nearest expiry" : "Expiry"} ${expiryTabLabel(expiryForLegs)}`
                : "No listed expiry"}
            </span>
            <span className="muted small">Build a leg</span>
          </div>
          <div className="strategy-picker-row">
            <label>
              Right
              <select
                value={pickRight}
                onChange={(event) => setPickRight(event.target.value as "call" | "put")}
              >
                <option value="call">Call</option>
                <option value="put">Put</option>
              </select>
            </label>
            <label>
              Strike
              <select value={pickStrike} onChange={(event) => setPickStrike(event.target.value)}>
                {legRows.map((row) => (
                  <option key={row.contract} value={row.strike}>
                    {fixed(row.strike, 2)} · {percent(row.iv, 1)}
                  </option>
                ))}
              </select>
            </label>
            <label>
              Side
              <select
                value={pickSide}
                onChange={(event) => setPickSide(event.target.value as OptionSide)}
              >
                <option value="Buy">Buy</option>
                <option value="Sell">Sell</option>
              </select>
            </label>
            <label>
              Qty
              <input
                value={pickQuantity}
                inputMode="decimal"
                onChange={(event) => setPickQuantity(event.target.value)}
              />
            </label>
            <button
              type="button"
              className="strategy-add-button"
              disabled={!manualRow}
              onClick={() => addLeg(manualRow, pickSide, pickQuantity)}
            >
              Add leg
            </button>
          </div>
        </div>

        <div className="strategy-selected">
          {selectedRow ? (
            <>
              <span>
                Selected <strong className="mono">{selectedRow.symbol}</strong>
              </span>
              <button
                type="button"
                className="ghost"
                onClick={() => addLeg(selectedRow, selectedSide, pickQuantity)}
              >
                Add {selectedSide.toLowerCase()} leg
              </button>
            </>
          ) : (
            <span className="muted">Select a chain row to add that contract quickly.</span>
          )}
        </div>

        {notice ? <div className="strategy-notice">{notice}</div> : null}

        <div className="strategy-legs">
          {legs.length === 0 ? (
            <div className="strategy-empty">
              Choose a preset or add a leg above. The payoff and IV surface update live.
            </div>
          ) : (
            <table className="data-table strategy-legs-table">
              <thead>
                <tr>
                  <th>Contract</th>
                  <th>Side</th>
                  <th>Qty</th>
                  <th>Mark</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {legs.map((leg, index) => {
                  const row = rows.find((entry) => entry.contract === leg.contract) ?? null;
                  const live = liveLegs[index] ?? leg;
                  return (
                    <tr key={`${leg.contract}:${index}`}>
                      <td>
                        <span className={`badge ${leg.right === "call" ? "buy" : "sell"}`}>
                          {leg.right.toUpperCase()}
                        </span>{" "}
                        <span className="mono">{leg.symbol}</span>
                        <span className="strategy-leg-meta">
                          K {fixed(String(leg.strike), 2)} · {expiryTabLabel(leg.expiryTs)}
                        </span>
                      </td>
                      <td>
                        <select
                          aria-label="Leg side"
                          value={leg.side}
                          onChange={(event) =>
                            updateLeg(index, { side: event.target.value as OptionSide })
                          }
                        >
                          <option value="Buy">Buy</option>
                          <option value="Sell">Sell</option>
                        </select>
                      </td>
                      <td>
                        <input
                          aria-label="Leg quantity"
                          className="strategy-qty"
                          value={leg.quantity}
                          inputMode="decimal"
                          onChange={(event) =>
                            updateLeg(index, {
                              quantity: Math.max(0, numeric(event.target.value)),
                            })
                          }
                        />
                      </td>
                      <td className="mono">{fixed(String(live.premium), 2)}</td>
                      <td className="strategy-leg-actions">
                        <button
                          type="button"
                          className="ghost"
                          disabled={!row}
                          onClick={() => row && onTradeLeg(row, leg.side)}
                        >
                          Ticket
                        </button>
                        <button
                          type="button"
                          className="ghost strategy-remove"
                          aria-label={`Remove ${leg.symbol}`}
                          onClick={() => removeLeg(index)}
                        >
                          ×
                        </button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </section>

      <div className="options-strategy-side">
        <section className="panel strategy-payoff-panel">
          <StrategyPayoffChart
            legs={liveLegs}
            underlying={underlyingPrice}
            multiplier={multiplier}
          />
          <div className="strategy-summary">
            <div>
              <span className="muted small">{netLabel}</span>
              <strong className={`mono ${summary.netPremium > 0 ? "sell" : summary.netPremium < 0 ? "buy" : ""}`}>
                ${usd(netValue, 0)}
              </strong>
            </div>
            <div>
              <span className="muted small">Max profit</span>
              <strong className="mono buy">{money(summary.maxProfit)}</strong>
            </div>
            <div>
              <span className="muted small">Max loss</span>
              <strong className="mono sell">{money(summary.maxLoss)}</strong>
            </div>
            <div className="strategy-breakevens">
              <span className="muted small">Breakeven</span>
              <strong className="mono">
                {summary.breakevens.length === 0
                  ? "—"
                  : summary.breakevens.map((value) => usd(value, 2)).join(" / ")}
              </strong>
            </div>
          </div>
        </section>
        <OptionsIvSurface rows={rows} expiry={expiry} underlyingPrice={underlyingPrice} />
      </div>
    </div>
  );
}
