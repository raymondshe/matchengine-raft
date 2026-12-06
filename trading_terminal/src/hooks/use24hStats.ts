// 24h contract statistics from the market-data service's 5-minute klines.
//
// Binance shows 24h change/high/low/volume next to mark/index/funding. Our
// service retains 5m rollups in TDengine, so 288 rows cover 24h without
// loading 1,440 one-minute rows. The hook is read-only and falls back to
// nulls when history is disabled or not yet materialized.

import { useEffect, useState } from "react";

export interface DayStats {
  changePct: number | null;
  open: number | null;
  high: number | null;
  low: number | null;
  volumeBase: number | null;
  volumeQuote: number | null;
  updatedAt: number | null;
}

const EMPTY: DayStats = {
  changePct: null,
  open: null,
  high: null,
  low: null,
  volumeBase: null,
  volumeQuote: null,
  updatedAt: null,
};

export function use24hStats(symbol: string | null): DayStats {
  const [stats, setStats] = useState<DayStats>(EMPTY);

  useEffect(() => {
    setStats(EMPTY);
    if (!symbol) return;
    let cancelled = false;
    let inFlight = false;
    const load = async () => {
      if (inFlight || document.hidden) return;
      inFlight = true;
      try {
        const response = await fetch(
          `/md/klines?symbol=${encodeURIComponent(symbol)}&interval=5m&limit=288`,
        );
        if (!response.ok) return;
        const rows = (await response.json()) as unknown;
        if (!Array.isArray(rows) || rows.length === 0) return;
        let high = Number.NEGATIVE_INFINITY;
        let low = Number.POSITIVE_INFINITY;
        let volumeBase = 0;
        let volumeQuote = 0;
        let open: number | null = null;
        let close: number | null = null;
        for (const row of rows) {
          if (!Array.isArray(row) || row.length < 6) continue;
          const rowOpen = Number(row[1]);
          const rowHigh = Number(row[2]);
          const rowLow = Number(row[3]);
          const rowClose = Number(row[4]);
          const base = Number(row[5]);
          const quote = row.length > 7 ? Number(row[7]) : 0;
          if (![rowOpen, rowHigh, rowLow, rowClose].every(Number.isFinite)) continue;
          // The history tier zero-fills windows before the first trade. Skip
          // them so the 24h open/high/low come from real prints.
          if (rowOpen <= 0 || rowClose <= 0 || rowHigh <= 0 || rowLow <= 0) continue;
          if (open === null) open = rowOpen;
          close = rowClose;
          high = Math.max(high, rowHigh);
          low = Math.min(low, rowLow);
          if (Number.isFinite(base)) volumeBase += base;
          if (Number.isFinite(quote)) volumeQuote += quote;
        }
        if (cancelled || open === null || close === null || !Number.isFinite(high)) return;
        setStats({
          changePct: open > 0 ? ((close - open) / open) * 100 : null,
          open,
          high,
          low,
          volumeBase,
          volumeQuote: volumeQuote > 0 ? volumeQuote : null,
          updatedAt: Date.now(),
        });
      } catch {
        // history may be disabled during startup; keep the last/empty stats
      } finally {
        inFlight = false;
      }
    };
    void load();
    const timer = setInterval(load, 30_000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [symbol]);

  return stats;
}
