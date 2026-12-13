// Underlying/contract mark poll for the options header and selected ticket.
// One request returns the underlying price, IV/Greeks and stress margins.

import { useEffect, useMemo, useRef, useState } from "react";
import type { FeedStatus } from "../lib/feed";
import {
  getOptionMark,
  type OptionChainRow,
  type OptionMark,
  type OptionMarkTick,
} from "../lib/options";
import type { DeskTarget } from "../lib/types";
import { useMarketFeed } from "./useMarketFeed";

const MARK_INTERVAL_MS = 3000;

export function useOptionMark(target: DeskTarget | null): OptionMark | null {
  const [mark, setMark] = useState<OptionMark | null>(null);

  useEffect(() => {
    setMark(null);
    if (!target) return;
    let cancelled = false;
    const tick = async () => {
      if (document.hidden) return;
      try {
        const next = await getOptionMark(target.id);
        if (!cancelled) setMark(next);
      } catch {
        // Keep the last mark; the chain and ticket surface freshness.
      }
    };
    void tick();
    const timer = setInterval(tick, MARK_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [target]);

  return mark;
}

/**
 * Underlying mark published by the market-data options projection.
 *
 * The pricer publishes one `MarkView` per underlying; market data maps each
 * contract to its discovered symbol and fans out `<underlying>@optionMarkPrice`
 * at the pricer cadence. The options header/chart consume that stream, so the
 * BFF `/options/v1/mark` poll is only a fallback when the feed is unavailable.
 */
export interface OptionUnderlyingMark {
  underlyingPrice: string;
  tsMs: number;
  healthy: boolean;
  status: FeedStatus;
}

export function useOptionUnderlyingMark(
  target: DeskTarget | null,
): OptionUnderlyingMark | null {
  const underlying = target?.options_underlying?.trim().toLowerCase() ?? "";
  const [mark, setMark] = useState<OptionUnderlyingMark | null>(null);
  // Ride the terminal's single `/md/ws`; the option mark projection is one
  // more subscription on that socket, not another connection.
  const sharedFeed = useMarketFeed();

  useEffect(() => {
    setMark(null);
    if (!underlying) return;
    let cancelled = false;
    let lastSample = 0;
    // The publisher keys `optionMarkPrice` frames by contract (`s`), while the
    // subscription is per underlying. Subscribe by stream and filter on the
    // `u` underlying code.
    const unsubscribe = sharedFeed.subscribeStream(
      [`${underlying}@optionMarkPrice`],
      (data) => {
        if (cancelled || String(data.e ?? "") !== "optionMarkPrice") return;
        const frameUnderlying = String(data.u ?? "").toLowerCase();
        if (frameUnderlying && frameUnderlying !== underlying) return;
        // One stream carries every contract for the underlying; every frame
        // repeats the same index/health/timestamp. Sampling once per 500 ms
        // avoids 146 React updates per pricer tick.
        const now = Date.now();
        if (now - lastSample < 500) return;
        lastSample = now;
        setMark({
          underlyingPrice: String(data.i ?? "0"),
          tsMs: Number(data.E ?? 0),
          healthy: data.h !== false,
          status: "connected",
        });
      },
    );

    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, [underlying, sharedFeed.subscribeStream]);

  useEffect(() => {
    setMark((current) => (current ? { ...current, status: sharedFeed.status } : current));
  }, [sharedFeed.status]);

  return mark;
}

/**
 * Latest per-contract mark from `<underlying>@optionMarkPrice`.
 *
 * The options publisher fans one frame out per contract on the underlying
 * stream. The chain keeps this map and patches rows at a 500 ms cadence, so
 * marks/IV/Greeks/stress/BBO stay live without a REST chain poll per second.
 */
export function useOptionMarkMap(
  target: DeskTarget | null,
): Map<number, OptionMarkTick> {
  const underlying = target?.options_underlying?.trim().toLowerCase() ?? "";
  const sharedFeed = useMarketFeed();
  const marksRef = useRef(new Map<number, OptionMarkTick>());
  const [marks, setMarks] = useState<Map<number, OptionMarkTick>>(new Map());

  useEffect(() => {
    marksRef.current = new Map();
    setMarks(new Map());
    if (!underlying) return;
    let cancelled = false;
    let dirty = false;

    const optional = (value: unknown): string | null =>
      value === null || value === undefined || value === "" ? null : String(value);

    const unsubscribe = sharedFeed.subscribeStream(
      [`${underlying}@optionMarkPrice`],
      (data) => {
        if (cancelled || String(data.e ?? "") !== "optionMarkPrice") return;
        const frameUnderlying = String(data.u ?? "").toLowerCase();
        if (frameUnderlying && frameUnderlying !== underlying) return;
        const contract = Number(data.contract ?? 0);
        if (!contract) return;
        marksRef.current.set(contract, {
          contract,
          symbol: String(data.s ?? ""),
          mark: String(data.mp ?? data.mark ?? "0"),
          iv: String(data.iv ?? ""),
          bidIv: optional(data.bidIv),
          askIv: optional(data.askIv),
          greeks: {
            delta: String(data.delta ?? ""),
            gamma: String(data.gamma ?? ""),
            vega: String(data.vega ?? ""),
            theta: String(data.theta ?? ""),
            rho: String(data.rho ?? ""),
          },
          stressIm: String(data.im ?? "0"),
          stressMm: String(data.mm ?? "0"),
          bid: Number(data.bo ?? 0) > 0 ? String(data.bo) : null,
          ask: Number(data.ao ?? 0) > 0 ? String(data.ao) : null,
          last: String(data.last ?? "0"),
          volume: String(data.volume ?? "0"),
          tsMs: Number(data.E ?? 0),
        });
        dirty = true;
      },
    );

    const timer = setInterval(() => {
      if (cancelled || !dirty) return;
      dirty = false;
      setMarks(new Map(marksRef.current));
    }, 500);

    return () => {
      cancelled = true;
      unsubscribe();
      clearInterval(timer);
    };
  }, [underlying, sharedFeed.subscribeStream]);

  return marks;
}

/**
 * Open interest by contract symbol from the public
 * `<underlying>@optionOpenInterest@<expiry>` streams. One subscription per
 * expiry covers every contract; frames carry the canonical contract `s`.
 */
export function useOptionOpenInterestMap(
  underlying: string,
  rows: OptionChainRow[],
): Map<string, string> {
  const keys = useMemo(() => {
    const expiries = new Set<string>();
    for (const row of rows) {
      const parts = row.symbol.split("-");
      if (parts.length >= 2 && parts[1]) expiries.add(parts[1]);
    }
    return [...expiries]
      .sort()
      .map((expiry) => `${underlying.trim().toLowerCase()}@optionOpenInterest@${expiry}`);
  }, [rows, underlying]);
  const key = keys.join("|");
  const valuesRef = useRef(new Map<string, string>());
  const [values, setValues] = useState<Map<string, string>>(new Map());
  const sharedFeed = useMarketFeed();

  useEffect(() => {
    valuesRef.current = new Map();
    setValues(new Map());
    if (keys.length === 0) return;
    let cancelled = false;
    let dirty = false;
    const unsubscribe = sharedFeed.subscribeStream(keys, (data) => {
      if (cancelled || String(data.e ?? "") !== "optionOpenInterest") return;
      const symbol = String(data.s ?? "");
      const value = String(data.sumOpenInterest ?? "");
      if (!symbol || !value) return;
      valuesRef.current.set(symbol, value);
      dirty = true;
    });
    const timer = setInterval(() => {
      if (cancelled || !dirty) return;
      dirty = false;
      setValues(new Map(valuesRef.current));
    }, 500);
    return () => {
      cancelled = true;
      unsubscribe();
      clearInterval(timer);
    };
    // `key` is the stable expiry-set identity; keys are rebuilt from it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, sharedFeed.subscribeStream]);

  return values;
}
