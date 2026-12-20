// Rolling samples of the pricer's underlying index price.
//
// The market-data WebSocket `<underlying>@optionMarkPrice` projection carries
// the underlying price and its timestamp. There is no index history endpoint,
// so the chart keeps the samples seen by this page. A repeated timestamp or
// price does not create a duplicate point.

import { useEffect, useRef, useState } from "react";
import type { UnderlyingSample } from "../components/options/OptionsChart";

const MAX_SAMPLES = 900;

export function useUnderlyingSamples(
  price: string | null | undefined,
  tsMs: number | null | undefined,
): UnderlyingSample[] {
  const [samples, setSamples] = useState<UnderlyingSample[]>([]);
  const lastKey = useRef<string>("");

  useEffect(() => {
    const value = Number(price ?? 0);
    if (!Number.isFinite(value) || value <= 0) return;
    const stamp = Number(tsMs ?? 0);
    const time = Math.floor((Number.isFinite(stamp) && stamp > 0 ? stamp : Date.now()) / 1_000);
    const key = `${time}:${value}`;
    if (key === lastKey.current) return;
    lastKey.current = key;
    setSamples((current) => {
      const next = [...current];
      if (next.length > 0 && next[next.length - 1].time === time) {
        next[next.length - 1] = { time, value };
      } else {
        next.push({ time, value });
      }
      return next.slice(-MAX_SAMPLES);
    });
  }, [price, tsMs]);

  return samples;
}
