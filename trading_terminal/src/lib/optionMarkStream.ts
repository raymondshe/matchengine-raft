// Options mark stream payload normalization.
//
// The additive `<underlying>@optionMarkPrice@batch` stream publishes one frame
// per pricer tick carrying every contract mark, alongside the legacy
// per-contract `<underlying>@optionMarkPrice` fan-out. Both shapes normalize to
// the same tick list so the header/chart and chain mark map accept either.

import type { OptionMarkTick } from "./options";

export interface OptionMarkFrame {
  underlying: string;
  index: string;
  tsMs: number;
  healthy: boolean;
  reason: string;
  epoch: number;
  ticks: OptionMarkTick[];
}

function optionalString(value: unknown): string | null {
  return value === null || value === undefined || value === "" ? null : String(value);
}

function parseTick(
  entry: Record<string, unknown>,
  frameTsMs: number,
): OptionMarkTick | null {
  const contract = Number(entry.contract ?? 0);
  if (!Number.isFinite(contract) || contract <= 0) return null;
  const symbol = String(entry.s ?? "");
  if (!symbol) return null;
  const hasBbo =
    entry.bo !== undefined ||
    entry.ao !== undefined ||
    entry.b !== undefined ||
    entry.a !== undefined;
  return {
    contract,
    symbol,
    mark: String(entry.mp ?? entry.mark ?? "0"),
    iv: String(entry.iv ?? ""),
    bidIv: optionalString(entry.bidIv),
    askIv: optionalString(entry.askIv),
    greeks: {
      delta: String(entry.delta ?? ""),
      gamma: String(entry.gamma ?? ""),
      vega: String(entry.vega ?? ""),
      theta: String(entry.theta ?? ""),
      rho: String(entry.rho ?? ""),
    },
    stressIm: String(entry.im ?? "0"),
    stressMm: String(entry.mm ?? "0"),
    bid: Number(entry.bo ?? 0) > 0 ? String(entry.bo) : null,
    ask: Number(entry.ao ?? 0) > 0 ? String(entry.ao) : null,
    last: String(entry.last ?? "0"),
    volume: String(entry.volume ?? "0"),
    tsMs: Number(entry.E ?? frameTsMs ?? 0) || frameTsMs,
    hasBbo,
  };
}

/** Compare two mark ticks, ignoring the frame timestamp. */
export function sameOptionMarkTick(
  a: OptionMarkTick,
  b: OptionMarkTick,
): boolean {
  return (
    a.symbol === b.symbol &&
    a.mark === b.mark &&
    a.iv === b.iv &&
    a.bidIv === b.bidIv &&
    a.askIv === b.askIv &&
    a.greeks.delta === b.greeks.delta &&
    a.greeks.gamma === b.greeks.gamma &&
    a.greeks.vega === b.greeks.vega &&
    a.greeks.theta === b.greeks.theta &&
    a.greeks.rho === b.greeks.rho &&
    a.stressIm === b.stressIm &&
    a.stressMm === b.stressMm &&
    a.bid === b.bid &&
    a.ask === b.ask &&
    a.last === b.last &&
    a.volume === b.volume &&
    a.hasBbo === b.hasBbo
  );
}

export function parseOptionMarkFrame(
  data: Record<string, unknown>,
): OptionMarkFrame | null {
  const event = String(data.e ?? "");
  if (event !== "optionMarkPrice" && event !== "optionMarkPriceBatch") {
    return null;
  }
  const tsMs = Number(data.E ?? 0);
  const epoch = Number(data.epoch ?? 0);
  const healthy = data.h !== false;
  const reason = String(data.reason ?? "");
  const underlying = String(data.u ?? "");
  const index = String(data.i ?? "0");
  if (event === "optionMarkPriceBatch") {
    const entries = Array.isArray(data.marks) ? data.marks : [];
    const ticks: OptionMarkTick[] = [];
    for (const raw of entries) {
      if (!raw || typeof raw !== "object") continue;
      const tick = parseTick(raw as Record<string, unknown>, tsMs);
      if (tick) ticks.push(tick);
    }
    return { underlying, index, tsMs, healthy, reason, epoch, ticks };
  }
  const tick = parseTick(data, tsMs);
  return {
    underlying,
    index,
    tsMs,
    healthy,
    reason,
    epoch,
    ticks: tick ? [tick] : [],
  };
}

export interface OptionOpenInterestUpdate {
  symbol: string;
  openInterest: string;
  openInterestUsd: string | null;
  expiration: string;
}

/**
 * Normalize the options OI frame. Our market-data payload uses
 * `optionOpenInterest` + `sumOpenInterest`; Binance-compatible aliases use
 * `openInterest` + `o`/`h`. The symbol is upper-cased so chain rows can look it
 * up regardless of the feed's casing.
 */
export function parseOptionOpenInterestFrame(
  data: Record<string, unknown>,
): OptionOpenInterestUpdate | null {
  const event = String(data.e ?? "");
  if (event !== "optionOpenInterest" && event !== "openInterest") return null;
  const symbol = String(data.s ?? "").trim();
  const value = data.sumOpenInterest ?? data.o;
  if (!symbol || value === undefined || value === null || value === "") return null;
  const usd = data.sumOpenInterestUsd ?? data.h;
  const expiration = String(
    data.expiration ?? symbol.split("-")[1] ?? "",
  ).trim();
  return {
    symbol: symbol.toUpperCase(),
    openInterest: String(value),
    openInterestUsd: usd === undefined || usd === null || usd === "" ? null : String(usd),
    expiration,
  };
}
