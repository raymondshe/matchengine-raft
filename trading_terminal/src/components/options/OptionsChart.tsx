// Contract/underlying chart for the options workspace.
//
// The contract tab reads the selected contract's tape/klines from the options
// market hook. The underlying tab samples the pricer's index price; the
// options ledger does not persist an index history, so this is a live rolling
// line rather than a backfilled candle series.

import { useEffect, useMemo, useRef, useState } from "react";
import {
  AreaSeries,
  CandlestickSeries,
  ColorType,
  createChart,
  type IChartApi,
  type ISeriesApi,
  type TickMarkType,
  type Time,
  type UTCTimestamp,
} from "lightweight-charts";
import type { BarInterval } from "../../lib/bars";
import { chartPriceFormat, type ChartPriceFormat } from "../../lib/chartPrice";
import {
  formatChartTick,
  formatChartTime,
  localChartShiftSeconds,
  toChartTime,
} from "../../lib/time";
import type { OptionsMarketState } from "../../hooks/useOptionsMarket";

export interface UnderlyingSample {
  time: number;
  value: number;
}

interface Props {
  market: OptionsMarketState;
  underlyingSamples: UnderlyingSample[];
  markHealthy: boolean;
  indexAvailable: boolean;
  symbol: string | null;
  /** Contract price tick; drives the contract chart's axis precision. */
  priceTick?: string | null;
  debug?: boolean;
}

type Mode = "contract" | "underlying";

export function OptionsChart({
  market,
  underlyingSamples,
  markHealthy,
  indexAvailable,
  symbol,
  priceTick = null,
  debug = false,
}: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<IChartApi | null>(null);
  const candleRef = useRef<ISeriesApi<"Candlestick"> | null>(null);
  const areaRef = useRef<ISeriesApi<"Area"> | null>(null);
  const [mode, setMode] = useState<Mode>("contract");
  const [interval, setInterval] = useState<BarInterval>("1s");
  const [chartVersion, setChartVersion] = useState(0);
  const [hasData, setHasData] = useState(false);
  const aliveRef = useRef(false);
  const contractFormat = useMemo(() => chartPriceFormat(priceTick), [priceTick]);
  const priceFormatRef = useRef<ChartPriceFormat>(contractFormat);
  priceFormatRef.current = contractFormat;

  // ---- create the chart for the active mode ----
  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    aliveRef.current = true;
    const chart = createChart(container, {
      autoSize: true,
      layout: {
        background: { type: ColorType.Solid, color: "transparent" },
        textColor: "#868f9f",
        fontSize: 11,
        attributionLogo: true,
      },
      grid: {
        vertLines: { color: "rgba(42, 46, 55, 0.6)" },
        horzLines: { color: "rgba(42, 46, 55, 0.6)" },
      },
      localization: {
        timeFormatter: (time: Time) => formatChartTime(time),
      },
      rightPriceScale: { borderColor: "#2b3139" },
      timeScale: {
        borderColor: "#2b3139",
        timeVisible: true,
        secondsVisible: interval === "1s",
        rightOffset: 6,
        barSpacing: 7,
        tickMarkFormatter: (time: Time, tickMarkType: TickMarkType, locale: string) =>
          formatChartTick(time, tickMarkType, locale),
      },
      crosshair: {
        mode: 0,
        vertLine: { color: "#5d6673", labelBackgroundColor: "#2b3139" },
        horzLine: { color: "#5d6673", labelBackgroundColor: "#2b3139" },
      },
    });
    chartRef.current = chart;
    if (mode === "contract") {
      candleRef.current = chart.addSeries(CandlestickSeries, {
        upColor: "#2ebd85",
        downColor: "#f6465d",
        borderUpColor: "#2ebd85",
        borderDownColor: "#f6465d",
        wickUpColor: "#2ebd85",
        wickDownColor: "#f6465d",
        priceFormat: priceFormatRef.current,
        priceLineVisible: false,
        lastValueVisible: true,
      });
    } else {
      areaRef.current = chart.addSeries(AreaSeries, {
        lineColor: "#f0b90b",
        topColor: "rgba(240, 185, 11, 0.28)",
        bottomColor: "rgba(240, 185, 11, 0.02)",
        lineWidth: 2,
        priceFormat: chartPriceFormat(undefined, 2),
        priceLineVisible: true,
        lastValueVisible: true,
      });
    }
    setHasData(false);
    setChartVersion((value) => value + 1);
    return () => {
      aliveRef.current = false;
      chartRef.current = null;
      candleRef.current = null;
      areaRef.current = null;
      try {
        chart.remove();
      } catch {
        // Already removed by the library's own teardown.
      }
    };
  }, [mode, interval]);

  useEffect(() => {
    if (!aliveRef.current) return;
    if (mode === "contract") {
      candleRef.current?.applyOptions({ priceFormat: contractFormat });
    } else {
      areaRef.current?.applyOptions({ priceFormat: chartPriceFormat(undefined, 2) });
    }
  }, [mode, chartVersion, contractFormat]);

  // ---- contract bars ----
  useEffect(() => {
    if (mode !== "contract" || !candleRef.current) return;
    const series = candleRef.current;
    const chart = chartRef.current;
    let active = true;
    let lastWindow: number | null = null;
    let painted = false;
    const unsubscribe = market.subscribeBars(interval, (bars) => {
      if (!active || !aliveRef.current || chartRef.current !== chart) return;
      const shift = localChartShiftSeconds();
      series.setData(
        bars.map((bar) => ({
          time: toChartTime(bar.time, shift) as UTCTimestamp,
          open: bar.open,
          high: bar.high,
          low: bar.low,
          close: bar.close,
        })),
      );
      setHasData(bars.length > 0);
      if (!bars.length) {
        painted = false;
        lastWindow = null;
        return;
      }
      const newest = bars[bars.length - 1].time;
      if (!painted || newest !== lastWindow) {
        try {
          chartRef.current?.timeScale().scrollToRealTime();
        } catch {
          // Disposed while the flush was queued.
        }
        painted = true;
      }
      lastWindow = newest;
    });
    return () => {
      active = false;
      unsubscribe();
    };
  }, [mode, interval, chartVersion, market.subscribeBars]);

  // ---- underlying samples ----
  useEffect(() => {
    if (!aliveRef.current || mode !== "underlying" || !areaRef.current) return;
    const shift = localChartShiftSeconds();
    areaRef.current.setData(
      underlyingSamples.map((sample) => ({
        time: toChartTime(sample.time, shift) as UTCTimestamp,
        value: sample.value,
      })),
    );
    setHasData(underlyingSamples.length > 0);
    if (underlyingSamples.length > 0) {
      try {
        chartRef.current?.timeScale().scrollToRealTime();
      } catch {
        // Disposed while the sample effect was queued.
      }
    }
  }, [mode, chartVersion, underlyingSamples]);

  const sourceLabel =
    market.source === "ws" ? "WebSocket" : market.source === "rest" ? "REST" : "no feed";

  return (
    <div className="panel options-chart-panel">
      <div className="panel-head options-chart-head">
        <div className="options-view-tabs" role="tablist" aria-label="Chart mode">
          <button
            type="button"
            className={mode === "contract" ? "active" : ""}
            onClick={() => setMode("contract")}
          >
            Contract
          </button>
          <button
            type="button"
            className={mode === "underlying" ? "active" : ""}
            onClick={() => setMode("underlying")}
          >
            Underlying
          </button>
        </div>
        <div className="options-chart-tools">
          {mode === "contract" ? (
            <div className="interval-toggle" role="tablist" aria-label="Contract interval">
              {(["1s", "1m"] as const).map((value) => (
                <button
                  key={value}
                  type="button"
                  className={value === interval ? "active" : ""}
                  onClick={() => setInterval(value)}
                >
                  {value}
                </button>
              ))}
            </div>
          ) : (
            <span className={markHealthy ? "chip good" : "chip warn"}>
              {markHealthy ? "live samples" : "stale mark"}
            </span>
          )}
          {debug ? <span className="chip neutral">{sourceLabel}</span> : null}
        </div>
      </div>
      <div className="options-chart-title muted small">
        {mode === "contract"
          ? `${symbol ?? "—"} · ${market.historyCount > 0 ? "intraday history loaded" : "live trades"}`
          : indexAvailable
            ? "Underlying index (live)"
            : "Underlying index unavailable"}
      </div>
      <div className="chart-wrap options-chart-wrap">
        <div ref={containerRef} className="chart-container" />
        {hasData ? null : (
          <div className="chart-empty">
            <span className="muted">
              {mode === "contract" ? "Waiting for contract trades…" : "Waiting for a fresh mark…"}
            </span>
            <span className="small muted">
              {mode === "contract"
                ? "Trades build the first candle as they arrive."
                : indexAvailable
                  ? "Waiting for the next underlying mark update."
                  : "Underlying index is unavailable for this contract right now."}
            </span>
          </div>
        )}
      </div>
    </div>
  );
}
