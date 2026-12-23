// Compact expiry payoff for the selected contract. The chart is illustrative:
// it uses the ticket premium and contract multiplier, not a margin simulation.

import { useMemo } from "react";
import { usd } from "../../lib/optionFormat";

interface Props {
  side: "Buy" | "Sell";
  right: "call" | "put";
  strike: number;
  premium: number;
  multiplier: number;
  contracts: number;
  underlying: number | null;
}

function payoffPerShare(
  spot: number,
  strike: number,
  premium: number,
  right: "call" | "put",
  long: boolean,
): number {
  const intrinsic =
    right === "call" ? Math.max(spot - strike, 0) : Math.max(strike - spot, 0);
  const value = intrinsic - premium;
  return long ? value : -value;
}

export function PayoffChart({
  side,
  right,
  strike,
  premium,
  multiplier,
  contracts,
  underlying,
}: Props) {
  const summary = useMemo(() => {
    const long = side === "Buy";
    const total = Math.max(multiplier, 0) * Math.max(contracts, 0);
    const breakeven = right === "call" ? strike + premium : strike - premium;
    const maxLoss = long
      ? premium * total
      : right === "call"
        ? Infinity
        : Math.max(strike - premium, 0) * total;
    const maxProfit = long
      ? right === "call"
        ? Infinity
        : Math.max(strike - premium, 0) * total
      : premium * total;
    return { long, breakeven, maxLoss, maxProfit, total };
  }, [side, right, strike, premium, multiplier, contracts]);

  const geometry = useMemo(() => {
    const fallback = Number.isFinite(underlying) && (underlying ?? 0) > 0 ? (underlying as number) : strike;
    const center = fallback || strike || 1;
    const width = Math.max(center * 0.6, strike * 0.3, 1);
    const low = Math.max(center - width, 0.0001);
    const high = center + width;
    const points: { x: number; y: number; spot: number; pnl: number }[] = [];
    const steps = 64;
    for (let index = 0; index <= steps; index += 1) {
      const spot = low + ((high - low) * index) / steps;
      const pnl = payoffPerShare(spot, strike, premium, right, summary.long) * summary.total;
      points.push({ x: index, y: pnl, spot, pnl });
    }
    const values = points.map((point) => point.pnl);
    const min = Math.min(0, ...values);
    const max = Math.max(0, ...values);
    const span = Math.max(max - min, Math.abs(max), Math.abs(min), 0.0001);
    const chartHeight = 92;
    const normal = (value: number) => 8 + ((max - value) / span) * chartHeight;
    const path = points
      .map((point, index) => `${index === 0 ? "M" : "L"}${((point.x / steps) * 260 + 8).toFixed(2)},${normal(point.pnl).toFixed(2)}`)
      .join(" ");
    const zero = normal(0);
    const strikeX = ((strike - low) / (high - low)) * 260 + 8;
    return { path, zero, strikeX, low, high };
  }, [right, strike, premium, summary, underlying]);

  const maxProfit = Number.isFinite(summary.maxProfit) ? `$${usd(summary.maxProfit, 0)}` : "Unlimited";
  const maxLoss = Number.isFinite(summary.maxLoss)
    ? `${summary.maxLoss > 0 ? "-" : ""}$${usd(Math.abs(summary.maxLoss), 0)}`
    : "Unlimited";

  return (
    <div className="option-payoff">
      <div className="option-payoff-head">
        <span className="muted small">Payoff at expiry</span>
        <span className={`badge ${summary.long ? "buy" : "sell"}`}>
          {summary.long ? "LONG" : "SHORT"} {right.toUpperCase()}
        </span>
      </div>
      <svg
        viewBox="0 0 276 116"
        role="img"
        tabIndex={0}
        aria-label={`Expiry payoff for ${side} ${right}, strike ${usd(strike, 2)}, premium ${usd(premium, 2)}: max profit ${maxProfit}, max loss ${maxLoss}, breakeven ${usd(summary.breakeven)}`}
      >
        <line x1="8" y1={geometry.zero} x2="268" y2={geometry.zero} className="payoff-zero" />
        <line
          x1={geometry.strikeX}
          y1="8"
          x2={geometry.strikeX}
          y2="104"
          className="payoff-strike"
        />
        <path d={geometry.path} className={`payoff-line ${summary.long ? "buy" : "sell"}`} />
        <text x={Math.min(Math.max(geometry.strikeX, 18), 244)} y="114" className="payoff-label">
          K {strike.toLocaleString("en-US", { maximumFractionDigits: 2 })}
        </text>
      </svg>
      <div className="option-payoff-stats">
        <div>
          <span className="muted small">Breakeven</span>
          <strong className="mono">{usd(summary.breakeven)}</strong>
        </div>
        <div>
          <span className="muted small">Max profit</span>
          <strong className="mono buy">{maxProfit}</strong>
        </div>
        <div>
          <span className="muted small">Max loss</span>
          <strong className="mono sell">{maxLoss}</strong>
        </div>
      </div>
    </div>
  );
}
