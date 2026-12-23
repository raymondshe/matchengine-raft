// Multi-leg expiry payoff preview for the strategy builder. The curve is
// illustrative and uses the leg premiums captured from the chain; it is not a
// margin or execution simulation.

import { useMemo } from "react";
import {
  strategyPayoffAtExpiry,
  type StrategyLeg,
} from "../../lib/optionsStrategy";
import { usd } from "../../lib/optionFormat";

interface Props {
  legs: readonly StrategyLeg[];
  underlying: number | null;
  multiplier?: number;
}

const WIDTH = 560;
const HEIGHT = 190;
const PAD_X = 14;
const PAD_TOP = 12;
const PAD_BOTTOM = 26;
const PLOT_W = WIDTH - PAD_X * 2;
const PLOT_H = HEIGHT - PAD_TOP - PAD_BOTTOM;

function numberOrNull(value: number | null | undefined): number | null {
  return value !== null && value !== undefined && Number.isFinite(value) && value > 0
    ? value
    : null;
}

export function StrategyPayoffChart({ legs, underlying, multiplier = 100 }: Props) {
  const geometry = useMemo(() => {
    const strikes = [...new Set(legs.map((leg) => leg.strike))]
      .filter((value) => Number.isFinite(value) && value > 0)
      .sort((left, right) => left - right);
    const center =
      numberOrNull(underlying) ??
      (strikes.length > 0 ? strikes[Math.floor(strikes.length / 2)] : 1);
    const near = strikes.length > 0 ? strikes[0] : center;
    const far = strikes.length > 0 ? strikes[strikes.length - 1] : center;
    const low = Math.max(0, Math.min(center * 0.55, near * 0.8));
    const high = Math.max(center * 1.45, far * 1.2, low + 1);
    const steps = 120;
    const samples = Array.from({ length: steps + 1 }, (_, index) => {
      const spot = low + ((high - low) * index) / steps;
      return {
        spot,
        value: strategyPayoffAtExpiry(legs, spot, multiplier),
      };
    });
    const values = samples.map((sample) => sample.value);
    const min = Math.min(0, ...values);
    const max = Math.max(0, ...values);
    const span = Math.max(max - min, Math.abs(max), Math.abs(min), 0.0001);
    const x = (spot: number) => PAD_X + ((spot - low) / (high - low)) * PLOT_W;
    const y = (value: number) => PAD_TOP + ((max - value) / span) * PLOT_H;
    const path = samples
      .map(
        (sample, index) =>
          `${index === 0 ? "M" : "L"}${x(sample.spot).toFixed(2)},${y(sample.value).toFixed(2)}`,
      )
      .join(" ");
    return {
      low,
      high,
      x,
      y,
      path,
      zero: y(0),
      strikes: strikes.filter((strike) => strike >= low && strike <= high),
      underlying: numberOrNull(underlying),
    };
  }, [legs, multiplier, underlying]);

  if (legs.length === 0) {
    return (
      <div className="strategy-payoff-empty">
        Add a leg or choose a preset to preview the expiry payoff.
      </div>
    );
  }

  return (
    <div className="strategy-payoff">
      <div className="strategy-payoff-head">
        <span className="muted small">Payoff at expiry</span>
        <span className="muted small">
          {legs.length} leg{legs.length === 1 ? "" : "s"} · {usd(geometry.low, 0)}–
          {usd(geometry.high, 0)}
        </span>
      </div>
      <svg
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        role="img"
        tabIndex={0}
        aria-label={`Expiry payoff for ${legs.length} option leg${legs.length === 1 ? "" : "s"}: ${legs
          .map(
            (leg) =>
              `${leg.side} ${leg.quantity} ${leg.right} ${usd(leg.strike, 2)} at ${usd(leg.premium, 2)}`,
          )
          .join("; ")}. Underlying range ${usd(geometry.low, 0)} to ${usd(geometry.high, 0)}.`}
      >
        <line x1={PAD_X} y1={geometry.zero} x2={WIDTH - PAD_X} y2={geometry.zero} className="payoff-zero" />
        {geometry.strikes.map((strike) => (
          <line
            key={strike}
            x1={geometry.x(strike)}
            y1={PAD_TOP}
            x2={geometry.x(strike)}
            y2={HEIGHT - PAD_BOTTOM}
            className="strategy-strike"
          />
        ))}
        {geometry.underlying !== null &&
        geometry.underlying >= geometry.low &&
        geometry.underlying <= geometry.high ? (
          <line
            x1={geometry.x(geometry.underlying)}
            y1={PAD_TOP}
            x2={geometry.x(geometry.underlying)}
            y2={HEIGHT - PAD_BOTTOM}
            className="strategy-underlying"
          />
        ) : null}
        <path d={geometry.path} className="payoff-line strategy-line" />
        <text x={PAD_X} y={HEIGHT - 6} className="payoff-label strategy-axis-label" textAnchor="start">
          {usd(geometry.low, 0)}
        </text>
        {geometry.underlying !== null &&
        geometry.underlying >= geometry.low &&
        geometry.underlying <= geometry.high ? (
          <text
            x={geometry.x(geometry.underlying)}
            y={PAD_TOP + 8}
            className="payoff-label strategy-underlying-label"
            textAnchor="middle"
          >
            S
          </text>
        ) : null}
        <text x={WIDTH - PAD_X} y={HEIGHT - 6} className="payoff-label strategy-axis-label" textAnchor="end">
          {usd(geometry.high, 0)}
        </text>
      </svg>
    </div>
  );
}
