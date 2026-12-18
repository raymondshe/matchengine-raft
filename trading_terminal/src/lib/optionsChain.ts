// Options chain resilience helpers.
//
// The chain page seeds one full snapshot per underlying. A pricer-backed target
// returns the whole surface in one read; a legacy ledger-only target returns
// one contract per target, so that path is capped and only runs after a
// successful primary read. Transient failures keep the last good rows and use
// bounded backoff with jitter; a circuit breaker pauses after repeated misses.

import {
  getOptionChain,
  type OptionChainPage,
  type OptionChainRow,
  type OptionMarkTick,
} from "./options";
import { isTransientFeedError } from "./feedErrors";
import type { DeskTarget } from "./types";

/** Backoff schedule for a failed chain read (1 s → 2 s → 5 s → 15 s → 30 s). */
export const OPTION_CHAIN_RETRY_MS = [1_000, 2_000, 5_000, 15_000, 30_000] as const;
export const OPTION_CHAIN_MAX_RETRY_MS = OPTION_CHAIN_RETRY_MS[OPTION_CHAIN_RETRY_MS.length - 1];
export const OPTION_CHAIN_CIRCUIT_FAILURES = 5;
/** Legacy ledger-only targets are read at most this many targets per retry. */
export const LEGACY_CHAIN_TARGET_CAP = 8;

export interface ChainRetryOutcome {
  failures: number;
  delayMs: number;
  circuitOpen: boolean;
}

export class OptionChainRetry {
  private failures = 0;
  private readonly random: () => number;

  constructor(random: () => number = Math.random) {
    this.random = random;
  }

  get failureCount(): number {
    return this.failures;
  }

  get circuitOpen(): boolean {
    return this.failures >= OPTION_CHAIN_CIRCUIT_FAILURES;
  }

  recordSuccess(): void {
    this.failures = 0;
  }

  recordFailure(): ChainRetryOutcome {
    this.failures += 1;
    const index = Math.min(this.failures - 1, OPTION_CHAIN_RETRY_MS.length - 1);
    const base = OPTION_CHAIN_RETRY_MS[index];
    const sample = Math.max(0, Math.min(1, this.random()));
    const jitter = 0.8 + sample * 0.4;
    const delayMs = Math.min(OPTION_CHAIN_MAX_RETRY_MS, Math.round(base * jitter));
    return {
      failures: this.failures,
      delayMs,
      circuitOpen: this.circuitOpen,
    };
  }
}

export interface OptionChainLoopOptions<T> {
  load: () => Promise<T>;
  onSuccess: (value: T) => void;
  onFailure: (error: unknown, outcome: ChainRetryOutcome) => void;
  isCancelled: () => boolean;
  wait: (delayMs: number) => Promise<void>;
  retry?: OptionChainRetry;
}

/**
 * Run one chain load and retry failures with bounded backoff until it succeeds
 * or the caller cancels. Exactly one request is in flight per retry interval.
 */
export async function runOptionChainLoop<T>(
  options: OptionChainLoopOptions<T>,
): Promise<void> {
  const retry = options.retry ?? new OptionChainRetry();
  while (!options.isCancelled()) {
    try {
      const value = await options.load();
      if (options.isCancelled()) return;
      retry.recordSuccess();
      options.onSuccess(value);
      return;
    } catch (error) {
      if (options.isCancelled()) return;
      const outcome = retry.recordFailure();
      options.onFailure(error, outcome);
      await options.wait(outcome.delayMs);
    }
  }
}

export interface OptionChainStrikePair {
  strike: string;
  value: number;
  expiryTs: number;
  call?: OptionChainRow;
  put?: OptionChainRow;
}

function strikeNumber(value: string): number {
  const parsed = Number(value);
  return Number.isFinite(parsed) ? parsed : 0;
}

/** Group calls/puts by expiry and strike, sorted expiry-major then strike. */
export function groupOptionChainStrikes(
  rows: readonly OptionChainRow[],
  expiry: number | "all",
): OptionChainStrikePair[] {
  const grouped = new Map<string, OptionChainStrikePair>();
  for (const row of rows) {
    if (expiry !== "all" && row.expiryTs !== expiry) continue;
    // In the All view the same strike repeats across expiries; key by both
    // so a later expiry cannot overwrite an earlier call/put.
    const key = `${row.expiryTs}:${row.strike}`;
    const entry = grouped.get(key) ?? {
      strike: row.strike,
      value: strikeNumber(row.strike),
      expiryTs: row.expiryTs,
    };
    if (row.option_side === "CALL") entry.call = row;
    else entry.put = row;
    grouped.set(key, entry);
  }
  return [...grouped.values()].sort(
    (a, b) => a.expiryTs - b.expiryTs || a.value - b.value,
  );
}

function centerStrikeIndex(
  group: readonly OptionChainStrikePair[],
  underlyingPrice: number | null | undefined,
): number {
  if (group.length === 0) return -1;
  const live =
    underlyingPrice !== null &&
    underlyingPrice !== undefined &&
    Number.isFinite(underlyingPrice) &&
    underlyingPrice > 0
      ? underlyingPrice
      : null;
  const target = live ?? group[Math.floor(group.length / 2)].value;
  let best = 0;
  let distance = Number.POSITIVE_INFINITY;
  group.forEach((entry, index) => {
    const next = Math.abs(entry.value - target);
    if (next < distance) {
      distance = next;
      best = index;
    }
  });
  return best;
}

function windowStrikeGroup(
  group: readonly OptionChainStrikePair[],
  window: number,
  underlyingPrice: number | null | undefined,
): OptionChainStrikePair[] {
  if (window <= 0 || group.length === 0) return [...group];
  const center = centerStrikeIndex(group, underlyingPrice);
  if (center < 0) return [...group];
  return group.slice(Math.max(0, center - window), center + window + 1);
}

export interface OptionChainFilter {
  window: number;
  minStrike: string;
  maxStrike: string;
  underlyingPrice: number | null | undefined;
}

/**
 * Apply strike min/max and the Around-ATM window per expiry. In the All view
 * the window is centered independently on each expiry so every expiry remains
 * reachable instead of slicing around one global combined index.
 */
export function filterOptionChainStrikes(
  strikes: readonly OptionChainStrikePair[],
  filter: OptionChainFilter,
): OptionChainStrikePair[] {
  const min = filter.minStrike.trim() ? Number(filter.minStrike) : Number.NEGATIVE_INFINITY;
  const max = filter.maxStrike.trim() ? Number(filter.maxStrike) : Number.POSITIVE_INFINITY;
  const filtered = strikes.filter(
    (entry) =>
      entry.value >= (Number.isFinite(min) ? min : Number.NEGATIVE_INFINITY) &&
      entry.value <= (Number.isFinite(max) ? max : Number.POSITIVE_INFINITY),
  );
  if (filter.window <= 0 || filtered.length === 0) return filtered;
  const groups = new Map<number, OptionChainStrikePair[]>();
  for (const entry of filtered) {
    const group = groups.get(entry.expiryTs) ?? [];
    group.push(entry);
    groups.set(entry.expiryTs, group);
  }
  return [...groups.values()].flatMap((group) =>
    windowStrikeGroup(group, filter.window, filter.underlyingPrice),
  );
}

/** ATM row keys (one per expiry) for highlighting each expiry's at-the-money strike. */
export function optionChainAtmKeys(
  strikes: readonly OptionChainStrikePair[],
  underlyingPrice: number | null | undefined,
): Set<string> {
  const groups = new Map<number, OptionChainStrikePair[]>();
  for (const entry of strikes) {
    const group = groups.get(entry.expiryTs) ?? [];
    group.push(entry);
    groups.set(entry.expiryTs, group);
  }
  const keys = new Set<string>();
  for (const group of groups.values()) {
    const center = centerStrikeIndex(group, underlyingPrice);
    if (center < 0) continue;
    const entry = group[center];
    keys.add(`${entry.expiryTs}:${entry.strike}`);
  }
  return keys;
}

export interface OptionChainLoadOptions {
  source: DeskTarget;
  targets: DeskTarget[];
  /** Overridable for tests. Defaults to the BFF chain client. */
  fetchPage?: (targetId: string) => Promise<OptionChainPage>;
}

/**
 * One bulk chain read per underlying. A pricer-backed source returns every
 * configured contract in the primary response. A legacy ledger-only source
 * returns its own contract; only then are the remaining targets read, capped
 * and concurrently bounded by `LEGACY_CHAIN_TARGET_CAP`. Failures never fan out
 * to other targets, so a pricer 503 produces one request per retry interval.
 */
export async function fetchOptionChainRows(
  options: OptionChainLoadOptions,
): Promise<OptionChainRow[]> {
  const fetchPage =
    options.fetchPage ??
    ((targetId: string) => getOptionChain(targetId, undefined, 500));
  const primary = await fetchPage(options.source.id);
  const rows: OptionChainRow[] = [...(primary.contracts ?? [])];
  if (
    !options.source.options_pricer &&
    rows.length <= 1 &&
    options.targets.length > 1
  ) {
    const extras = options.targets
      .filter((target) => target.id !== options.source.id)
      .slice(0, Math.max(0, LEGACY_CHAIN_TARGET_CAP - 1));
    const pages = await Promise.all(extras.map((target) => fetchPage(target.id)));
    for (const page of pages) rows.push(...(page.contracts ?? []));
  }
  const seen = new Set<number>();
  return rows.filter((row) => {
    if (seen.has(row.contract)) return false;
    seen.add(row.contract);
    return true;
  });
}

function positiveNumber(value: string | null | undefined): boolean {
  if (value === null || value === undefined || value.trim() === "") return false;
  const parsed = Number(value);
  return Number.isFinite(parsed) && parsed > 0;
}

function greeksPresent(greeks: OptionChainRow["greeks"] | undefined): boolean {
  if (!greeks) return false;
  return [greeks.delta, greeks.gamma, greeks.vega, greeks.theta, greeks.rho].some((value) => {
    if (value === null || value === undefined || value === "") return false;
    const parsed = Number(value);
    return Number.isFinite(parsed) && parsed !== 0;
  });
}

function pickPositive(live: string | undefined, fallback: string): string {
  return live !== undefined && positiveNumber(live) ? live : fallback;
}

/**
 * Merge the full REST chain projection into the catalog-owned rows. Structure
 * and contract ids stay from the catalog; BBO/mark/IV/Greeks/stress/volume/OI
 * and timestamps come from the REST snapshot so the chain renders quotes even
 * when the public WebSocket mark stream is unavailable.
 */
export function mergeChainProjection(
  catalogRows: OptionChainRow[],
  restRows: OptionChainRow[],
): OptionChainRow[] {
  if (catalogRows.length === 0) return restRows;
  const liveByContract = new Map<number, OptionChainRow>();
  for (const row of restRows) liveByContract.set(row.contract, row);
  return catalogRows.map((row) => {
    const live = liveByContract.get(row.contract);
    if (!live) return row;
    return {
      ...row,
      status: live.status?.trim() ? live.status : row.status,
      tradingStatus: live.tradingStatus?.trim()
        ? live.tradingStatus
        : row.tradingStatus,
      lastTradeTs: live.lastTradeTs ?? row.lastTradeTs ?? null,
      settlementTs: live.settlementTs ?? row.settlementTs ?? null,
      cutoffTime: live.cutoffTime ?? row.cutoffTime ?? null,
      bid: pickPositive(live.bid, row.bid),
      ask: pickPositive(live.ask, row.ask),
      last: pickPositive(live.last, row.last),
      mark: pickPositive(live.mark, row.mark),
      iv: pickPositive(live.iv, row.iv),
      bidIv: live.bidIv ?? row.bidIv ?? null,
      askIv: live.askIv ?? row.askIv ?? null,
      greeks: greeksPresent(live.greeks) ? live.greeks : row.greeks,
      openInterest: pickPositive(live.openInterest, row.openInterest),
      volume: pickPositive(live.volume, row.volume),
      stressImPerContract: pickPositive(
        live.stressImPerContract,
        row.stressImPerContract,
      ),
      stressMmPerContract: pickPositive(
        live.stressMmPerContract,
        row.stressMmPerContract,
      ),
      tsMs: Math.max(row.tsMs || 0, live.tsMs || 0),
    };
  });
}

/**
 * Apply live WebSocket mark frames over the REST/catalog rows. A frame's BBO
 * is authoritative when present (zero clears a stale quote); frames without
 * BBO fields leave the REST quote untouched. Marks/IV/Greeks/stress fall back
 * to the row when the frame carries a zero/empty placeholder.
 */
export function applyLiveMarkOverrides(
  rows: OptionChainRow[],
  marks: Map<number, OptionMarkTick>,
): OptionChainRow[] {
  if (marks.size === 0) return rows;
  return rows.map((row) => {
    const tick = marks.get(row.contract);
    if (!tick) return row;
    const overrideBbo = tick.hasBbo ?? true;
    return {
      ...row,
      mark: pickPositive(tick.mark, row.mark),
      iv: pickPositive(tick.iv, row.iv),
      last: pickPositive(tick.last, row.last),
      volume: pickPositive(tick.volume, row.volume),
      bidIv: overrideBbo ? (tick.bid ? tick.bidIv : null) : (row.bidIv ?? null),
      askIv: overrideBbo ? (tick.ask ? tick.askIv : null) : (row.askIv ?? null),
      greeks: greeksPresent(tick.greeks) ? tick.greeks : row.greeks,
      stressImPerContract: pickPositive(tick.stressIm, row.stressImPerContract),
      stressMmPerContract: pickPositive(tick.stressMm, row.stressMmPerContract),
      bid: overrideBbo ? (tick.bid ?? "0") : row.bid,
      ask: overrideBbo ? (tick.ask ?? "0") : row.ask,
      tsMs: tick.tsMs || row.tsMs,
    };
  });
}

/**
 * Filter a fetched chain snapshot to rows the BFF maps to a configured engine
 * target and whose expiry has not passed. Keeping only mapped contracts stops
 * the ticket from reserving collateral for a contract no dispatcher can write.
 */
export function filterMappedChainRows(
  rows: OptionChainRow[],
  targets: DeskTarget[],
  now: number,
): OptionChainRow[] {
  const mapped = new Set(
    targets
      .map((target) => target.options_contract)
      .filter((value): value is number => typeof value === "number" && value > 0),
  );
  const seen = new Set<number>();
  return rows.filter((row) => {
    if (row.expiryTs <= now) return false;
    if (seen.has(row.contract)) return false;
    if (mapped.size > 0 && !mapped.has(row.contract)) return false;
    seen.add(row.contract);
    return true;
  });
}

/** Human-facing chain degradation copy shared by the header chip and banner. */
export function chainDegradedCopy(args: {
  retryInMs: number | null;
  circuitOpen: boolean;
  hasLastGood: boolean;
}): string {
  if (args.circuitOpen) {
    return args.hasLastGood
      ? "Chain feed degraded — showing last good snapshot; retries backed off to 30s."
      : "Chain feed degraded — waiting for a snapshot; retries backed off to 30s.";
  }
  const retrySeconds =
    args.retryInMs !== null && Number.isFinite(args.retryInMs)
      ? Math.max(1, Math.ceil(args.retryInMs / 1_000))
      : null;
  const suffix = retrySeconds === null ? "" : ` Retrying in ${retrySeconds}s.`;
  return args.hasLastGood
    ? `Chain feed degraded — showing last good snapshot.${suffix}`
    : `Chain feed degraded — waiting for a snapshot.${suffix}`;
}

/** Transient feed failures are expected during rolls; surface via degraded UI. */
export function isTransientChainError(error: unknown): boolean {
  return isTransientFeedError(error);
}
