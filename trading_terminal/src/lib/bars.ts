// OHLCV bars for the terminal chart.
//
// The market-data service publishes `kline_*` frames, but the engine only
// emits a bar for a window when a *later* fill lands in the same (or a newer)
// window: the first fill of every window is suppressed and nothing ticks on a
// timer. A quiet market therefore produces no kline frames at all, and the
// last bar never closes.
//
// So the terminal derives bars from the trade stream, which is always flowing,
// and layers the service's bars on top: a trade gives an instant candle, a
// server bar is authoritative for the window it covers (it carries the exact
// volume/trade count and the closed flag). Both use the same window anchor —
// `floor(ts / interval) * interval` — so they merge cleanly.

/** Intervals the terminal chart offers, matching the advertised kline streams. */
export const BAR_INTERVALS_MS = {
  "1s": 1_000,
  "1m": 60_000,
  "5m": 300_000,
  "15m": 900_000,
  "30m": 1_800_000,
  "1h": 3_600_000,
  "4h": 14_400_000,
  "1d": 86_400_000,
} as const;

export type BarInterval = keyof typeof BAR_INTERVALS_MS;

/** Interval tabs in display order for every terminal chart. */
export const CHART_INTERVALS: readonly BarInterval[] = [
  "1s",
  "1m",
  "5m",
  "15m",
  "30m",
  "1h",
  "4h",
  "1d",
];

/** Binance-style label for an interval tab (`1h` -> `1H`, `1d` -> `1D`). */
export function chartIntervalLabel(option: BarInterval): string {
  return option === "1h" ? "1H" : option === "4h" ? "4H" : option === "1d" ? "1D" : option;
}

export interface Bar {
  /** Window start in seconds, the value lightweight-charts takes as `time`. */
  time: number;
  open: number;
  high: number;
  low: number;
  close: number;
  volume: number;
  /** Set by a server bar that has rolled over; trades never clear it. */
  closed: boolean;
}

/** Value equality for two immutable bar snapshots. */
export function barsEqual(left: Bar, right: Bar): boolean {
  return (
    left.time === right.time &&
    left.open === right.open &&
    left.high === right.high &&
    left.low === right.low &&
    left.close === right.close &&
    left.volume === right.volume &&
    left.closed === right.closed
  );
}

/** Newest windows kept per interval; older ones fall off the left edge. */
const MAX_WINDOWS = 1_800;

function isInterval(label: string): label is BarInterval {
  return Object.hasOwn(BAR_INTERVALS_MS, label);
}

export class BarStore {
  private windows = new Map<BarInterval, Map<number, Bar>>();
  // Per-interval dirty versions. `series` caches its ascending snapshot and
  // returns the same array reference until the interval actually changes, so
  // 10 Hz consumers can skip sorting, copying and repainting idle charts.
  private versions = new Map<BarInterval, number>();
  private snapshots = new Map<BarInterval, { version: number; bars: Bar[] }>();

  reset(): void {
    this.windows.clear();
    for (const label of Object.keys(BAR_INTERVALS_MS) as BarInterval[]) {
      this.touch(label);
    }
  }

  /** Folds one trade print into every interval. */
  addTrade(tsMs: number, price: number, volume: number): void {
    if (!Number.isFinite(tsMs) || tsMs <= 0 || !Number.isFinite(price) || price <= 0) return;
    const size = Number.isFinite(volume) && volume > 0 ? volume : 0;
    const changed: BarInterval[] = [];

    for (const label of Object.keys(BAR_INTERVALS_MS) as BarInterval[]) {
      const intervalMs = BAR_INTERVALS_MS[label];
      const time = Math.floor(tsMs / intervalMs) * (intervalMs / 1_000);
      const book = this.book(label);
      const bar = book.get(time);
      if (bar) {
        // A server/history bar marked closed is final; trades never rewrite it.
        if (bar.closed) continue;
        // Store a fresh snapshot instead of mutating in place: a previously
        // published array keeps the values the chart last painted, which is
        // what lets incremental updates diff only the tail.
        const next: Bar = {
          time,
          open: bar.open,
          high: Math.max(bar.high, price),
          low: Math.min(bar.low, price),
          close: price,
          volume: bar.volume + size,
          closed: false,
        };
        if (barsEqual(bar, next)) continue;
        book.set(time, next);
        changed.push(label);
      } else {
        // Do not resurrect an older window as a live bar once a newer window
        // has already been declared closed by the service or history.
        let superseded = false;
        for (const [closedTime, closedBar] of book) {
          if (closedBar.closed && closedTime >= time) {
            superseded = true;
            break;
          }
        }
        if (superseded) continue;
        book.set(time, { time, open: price, high: price, low: price, close: price, volume: size, closed: false });
        this.trim(book);
        changed.push(label);
      }
    }
    for (const label of changed) this.touch(label);
  }

  /**
   * Replaces a window with a server bar. A closed bar is final: later partial
   * frames for the same window (which the service still sends from its cache)
   * cannot reopen or rewrite it.
   */
  applyServerBar(
    interval: string,
    bar: { time: number; open: number; high: number; low: number; close: number; volume: number; closed: boolean },
  ): void {
    if (!isInterval(interval)) return;
    const numbers = [bar.time, bar.open, bar.high, bar.low, bar.close, bar.volume];
    if (!numbers.every((value) => Number.isFinite(value)) || bar.time <= 0) return;

    const book = this.book(interval);
    const existing = book.get(bar.time);
    if (existing?.closed) return;
    const next: Bar = { ...bar };
    if (existing && barsEqual(existing, next)) return;
    book.set(bar.time, next);
    this.trim(book);
    this.touch(interval);
  }

  /**
   * Seeds the store with bars read from `GET /klines`.
   *
   * Values arrive as canonical decimal strings on the wire and are narrowed to
   * chart numbers here; the store and API keep all 18 digits. A closed history
   * bar is final and is never reopened by a later partial frame.
   */
  applyHistoryBars(interval: string, bars: Bar[]): void {
    if (!isInterval(interval) || !bars.length) return;
    const book = this.book(interval);
    let changed = false;
    for (const bar of bars) {
      if (!Number.isFinite(bar.time) || bar.time <= 0) continue;
      const existing = book.get(bar.time);
      if (existing?.closed && !bar.closed) continue;
      const next: Bar = { ...bar };
      if (existing && barsEqual(existing, next)) continue;
      book.set(bar.time, next);
      changed = true;
    }
    if (changed) {
      this.trim(book);
      this.touch(interval);
    }
  }

  /** Monotonic per-interval dirty version; unchanged intervals keep their value. */
  version(interval: BarInterval): number {
    return this.versions.get(interval) ?? 0;
  }

  /**
   * Ascending-time snapshot for the chart. Returns the same array reference
   * while the interval has not changed since the previous call.
   */
  series(interval: BarInterval): Bar[] {
    const version = this.version(interval);
    const cached = this.snapshots.get(interval);
    if (cached && cached.version === version) return cached.bars;
    const book = this.windows.get(interval);
    const bars = book
      ? [...book.values()].sort((left, right) => left.time - right.time)
      : [];
    this.snapshots.set(interval, { version, bars });
    return bars;
  }

  private book(interval: BarInterval): Map<number, Bar> {
    let book = this.windows.get(interval);
    if (!book) {
      book = new Map();
      this.windows.set(interval, book);
    }
    return book;
  }

  private trim(book: Map<number, Bar>): void {
    if (book.size <= MAX_WINDOWS) return;
    const oldest = [...book.keys()].sort((left, right) => left - right);
    for (const time of oldest.slice(0, book.size - MAX_WINDOWS)) book.delete(time);
  }

  private touch(interval: BarInterval): void {
    this.versions.set(interval, this.version(interval) + 1);
  }
}

/** A chart subscriber that remembers the last snapshot it was handed. */
export interface BarSubscriber {
  interval: BarInterval;
  handler: (bars: Bar[]) => void;
  last?: Bar[];
}

/**
 * Hands each subscriber its interval snapshot only when the store's dirty
 * version changed since the previous publication.
 */
export function publishBars(
  store: BarStore,
  subscribers: Iterable<BarSubscriber>,
  force = false,
): void {
  for (const subscriber of subscribers) {
    const next = store.series(subscriber.interval);
    if (!force && next === subscriber.last) continue;
    subscriber.last = next;
    subscriber.handler(next);
  }
}
