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
import {
  parseOptionMarkFrame,
  parseOptionOpenInterestFrame,
} from "../lib/optionMarkStream";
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
 * contract to its discovered symbol and serves `<underlying>@optionMarkPrice`
 * (per-contract frames) and `<underlying>@optionMarkPrice@batch` (one frame
 * per tick). The options header/chart consume that stream, so the BFF
 * `/options/v1/mark` poll is only a fallback when the feed is unavailable.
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
  const batch = sharedFeed.advertised.includes("optionMarkPrice@batch");

  useEffect(() => {
    setMark(null);
    if (!underlying) return;
    let cancelled = false;
    let lastSampleAt = 0;
    let lastFrameTs = 0;
    // Subscribe to the additive batch frame when advertised; older market-data
    // deployments still emit one frame per contract on the singular stream.
    const stream = `${underlying}@${batch ? "optionMarkPrice@batch" : "optionMarkPrice"}`;
    const unsubscribe = sharedFeed.subscribeStream([stream], (data) => {
      if (cancelled) return;
      const frame = parseOptionMarkFrame(data);
      if (!frame) return;
      const frameUnderlying = frame.underlying.toLowerCase();
      if (frameUnderlying && frameUnderlying !== underlying) return;
      if (frame.tsMs > 0 && frame.tsMs <= lastFrameTs) return;
      // A legacy single-contract stream repeats the same index/health on every
      // frame. Sampling once per 500 ms avoids hundreds of React updates per
      // pricer tick; the batch frame arrives once per tick anyway.
      const now = Date.now();
      if (!batch && now - lastSampleAt < 500) return;
      lastFrameTs = frame.tsMs || lastFrameTs;
      lastSampleAt = now;
      setMark({
        underlyingPrice: frame.index,
        tsMs: frame.tsMs,
        healthy: frame.healthy,
        status: "connected",
      });
    });

    return () => {
      cancelled = true;
      unsubscribe();
    };
  }, [underlying, batch, sharedFeed.subscribeStream]);

  useEffect(() => {
    setMark((current) => (current ? { ...current, status: sharedFeed.status } : current));
  }, [sharedFeed.status]);

  return mark;
}

/**
 * Latest per-contract marks from `<underlying>@optionMarkPrice` or its batch
 * frame. The chain keeps this map and patches rows at a 500 ms cadence, so
 * marks/IV/Greeks/stress/BBO stay live without a REST chain poll per second.
 */
export function useOptionMarkMap(
  target: DeskTarget | null,
): Map<number, OptionMarkTick> {
  const underlying = target?.options_underlying?.trim().toLowerCase() ?? "";
  const sharedFeed = useMarketFeed();
  const batch = sharedFeed.advertised.includes("optionMarkPrice@batch");
  const marksRef = useRef(new Map<number, OptionMarkTick>());
  const [marks, setMarks] = useState<Map<number, OptionMarkTick>>(new Map());

  useEffect(() => {
    marksRef.current = new Map();
    setMarks(new Map());
    if (!underlying) return;
    let cancelled = false;
    let dirty = false;
    const stream = `${underlying}@${batch ? "optionMarkPrice@batch" : "optionMarkPrice"}`;
    const unsubscribe = sharedFeed.subscribeStream([stream], (data) => {
      if (cancelled) return;
      const frame = parseOptionMarkFrame(data);
      if (!frame) return;
      const frameUnderlying = frame.underlying.toLowerCase();
      if (frameUnderlying && frameUnderlying !== underlying) return;
      for (const tick of frame.ticks) {
        marksRef.current.set(tick.contract, tick);
        dirty = true;
      }
    });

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
  }, [underlying, batch, sharedFeed.subscribeStream]);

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
      if (cancelled) return;
      const update = parseOptionOpenInterestFrame(data);
      if (!update) return;
      valuesRef.current.set(update.symbol, update.openInterest);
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
