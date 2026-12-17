// TP/SL helpers: percent-move and ROE-based trigger prices for an isolated
// perp position. Formatting to the price tick happens in the editor.

import { roundDecimalToStep } from "./decimal";
import type { DeskPerpPosition } from "./types";

export type TpSlTriggerKind = "take_profit" | "stop_loss";

export function positionIsLong(entry: DeskPerpPosition): boolean {
  return Number(entry.position.size) > 0;
}

export function tpSlPrice(
  entry: DeskPerpPosition,
  kind: TpSlTriggerKind,
  basis: "move" | "roe",
  value: number,
  tick?: string | null,
): string | null {
  const size = Math.abs(Number(entry.position.size));
  const entryPrice = Number(entry.position.entry_price);
  const margin = Number(entry.position.margin);
  if (!Number.isFinite(size) || size <= 0 || !Number.isFinite(entryPrice) || entryPrice <= 0) {
    return null;
  }
  if (!Number.isFinite(value) || value <= 0) return null;
  const long = positionIsLong(entry);
  // Profit direction is up for a long and down for a short.
  const profitSign = long ? 1 : -1;
  const direction =
    kind === "take_profit" ? profitSign : -profitSign;
  let delta: number;
  if (basis === "move") {
    delta = entryPrice * (value / 100) * direction;
  } else {
    if (!Number.isFinite(margin) || margin <= 0) return null;
    const pnl = margin * (value / 100);
    delta = (pnl / size) * direction;
  }
  const raw = entryPrice + delta;
  if (!Number.isFinite(raw) || raw <= 0) return null;
  const rounded = tick ? roundDecimalToStep(String(raw), tick) : null;
  const text = rounded ?? raw.toFixed(8);
  return String(Number(text));
}
