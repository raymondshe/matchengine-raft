// Candlestick + volume chart on lightweight-charts v5 (the same library the
// market-data system's page embeds).
//
// Bars arrive pre-aggregated from the feed provider (tape first, server kline
// frames layered on top), so this component only paints: create the chart once
// and call `setData` with the whole series on every flush. `setData` instead of
// `update` removes the out-of-order/`Cannot update oldest data` class of errors,
// and switching symbol or interval simply yields a new array.

import { useEffect, useMemo, useRef, useState } from "react";
import {
  CandlestickSeries,
  ColorType,
  HistogramSeries,
  LineStyle,
  createChart,
  type AutoscaleInfo,
  type IChartApi,
  type IPriceLine,
  type ISeriesApi,
  type TickMarkType,
  type Time,
  type UTCTimestamp,
} from "lightweight-charts";
import { useMarketFeed } from "../hooks/useMarketFeed";
import { chartPriceFormat, type ChartPriceFormat } from "../lib/chartPrice";
import {
  formatChartTick,
  formatChartTime,
  localChartShiftSeconds,
  toChartTime,
} from "../lib/time";

interface Props {
  /** Engine SymbolConfig.price_tick (the order book's price increment). */
  priceTick?: string | null;
  /** Engine SymbolConfig.price_decimals (fallback when tick is unavailable). */
  priceDecimals?: number | null;
}

export function Chart({ priceTick = null, priceDecimals = null }: Props = {}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<IChartApi | null>(null);
  const candlesRef = useRef<ISeriesApi<"Candlestick"> | null>(null);
  const volumeRef = useRef<ISeriesApi<"Histogram"> | null>(null);
  const markLineRef = useRef<IPriceLine | null>(null);
  const markValueRef = useRef<number | null>(null);
  // A dispose can race a queued flush or an effect cleanup. Every chart call
  // checks this guard; lightweight-charts throws "Object is disposed" for an
  // API call on a removed chart/series.
  const aliveRef = useRef(false);
  const {
    interval,
    subscribeBars,
    historyCount,
    historyError,
    markPrice,
    symbol,
    symbols,
  } = useMarketFeed();
  const [hasBars, setHasBars] = useState(false);
  const [sparse, setSparse] = useState(false);
  const feedSymbol = symbols.find((entry) => entry.symbol === symbol);
  const priceFormat = useMemo(
    () =>
      chartPriceFormat(
        priceTick ?? feedSymbol?.price_tick ?? null,
        priceDecimals ?? feedSymbol?.price_decimals ?? null,
      ),
    [priceTick, priceDecimals, feedSymbol?.price_tick, feedSymbol?.price_decimals],
  );
  const priceFormatRef = useRef<ChartPriceFormat>(priceFormat);
  priceFormatRef.current = priceFormat;

  // ---- create the chart once ----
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
        secondsVisible: true,
        rightOffset: 6,
        barSpacing: 6,
        tickMarkFormatter: (time: Time, tickMarkType: TickMarkType, locale: string) =>
          formatChartTick(time, tickMarkType, locale),
      },
      crosshair: {
        mode: 0,
        vertLine: { color: "#5d6673", labelBackgroundColor: "#2b3139" },
        horzLine: { color: "#5d6673", labelBackgroundColor: "#2b3139" },
      },
    });

    const candles = chart.addSeries(CandlestickSeries, {
      upColor: "#2ebd85",
      downColor: "#f6465d",
      borderUpColor: "#2ebd85",
      borderDownColor: "#f6465d",
      wickUpColor: "#2ebd85",
      wickDownColor: "#f6465d",
      // Match the order book's tick precision instead of the library's
      // 2-decimal default (for example 0.00001 -> 5 decimal digits).
      priceFormat: priceFormatRef.current,
      // The right-axis label carries the last price; the dashed line across
      // the plot would sit on top of a flat one-trade candle.
      priceLineVisible: false,
      lastValueVisible: true,
      // Price lines do not participate in autoscaling. Extend the candle
      // range with the live mark so the perp mark line stays visible when the
      // mark trades outside the current bar range.
      autoscaleInfoProvider: (original: () => AutoscaleInfo | null) => {
        const info = original();
        const mark = markValueRef.current;
        if (!info || info.priceRange === null || mark === null) return info;
        return {
          ...info,
          priceRange: {
            minValue: Math.min(info.priceRange.minValue, mark),
            maxValue: Math.max(info.priceRange.maxValue, mark),
          },
        };
      },
    });
    const volume = chart.addSeries(HistogramSeries, {
      priceFormat: { type: "volume" },
      priceScaleId: "",
      priceLineVisible: false,
      lastValueVisible: false,
    });
    volume.priceScale().applyOptions({ scaleMargins: { top: 0.82, bottom: 0 } });

    chartRef.current = chart;
    candlesRef.current = candles;
    volumeRef.current = volume;

    return () => {
      aliveRef.current = false;
      chartRef.current = null;
      candlesRef.current = null;
      volumeRef.current = null;
      try {
        chart.remove();
      } catch {
        // Already removed by the library's own teardown.
      }
    };
  }, []);

  // ---- keep the price axis on the active symbol's tick precision ----
  useEffect(() => {
    const candles = candlesRef.current;
    if (!aliveRef.current || !candles) return;
    candles.applyOptions({ priceFormat });
  }, [priceFormat]);

  // ---- mark-price line (perp and delivery; the stream is silent for spot) ----
  useEffect(() => {
    const candles = candlesRef.current;
    if (!aliveRef.current || !candles) return;
    if (markLineRef.current) {
      try {
        candles.removePriceLine(markLineRef.current);
      } catch {
        // The chart was disposed between the effect and its cleanup.
      }
      markLineRef.current = null;
    }
    const price = Number(markPrice?.p ?? 0);
    markValueRef.current = Number.isFinite(price) && price > 0 ? price : null;
    const scale = chartRef.current?.priceScale("right");
    if (scale?.options().autoScale) scale.applyOptions({ autoScale: true });
    if (!Number.isFinite(price) || price <= 0) return;
    markLineRef.current = candles.createPriceLine({
      price,
      color: "#f0b90b",
      lineWidth: 1,
      lineStyle: LineStyle.Dashed,
      axisLabelVisible: true,
      title: "Mark",
    });
    return () => {
      if (aliveRef.current && markLineRef.current) {
        try {
          candles.removePriceLine(markLineRef.current);
        } catch {
          // Disposed with the chart.
        }
        markLineRef.current = null;
      }
    };
  }, [markPrice?.p]);

  // ---- follow the selected interval ----
  useEffect(() => {
    const chart = chartRef.current;
    const candles = candlesRef.current;
    const volume = volumeRef.current;
    if (!aliveRef.current || !chart || !candles || !volume) return;

    chart.timeScale().applyOptions({ secondsVisible: interval === "1s" });

    let lastWindow: number | null = null;
    let painted = false;

    const unsubscribe = subscribeBars(interval, (bars) => {
      if (!aliveRef.current || chartRef.current !== chart) return;
      const shift = localChartShiftSeconds();
      candles.setData(
        bars.map((bar) => ({
          time: toChartTime(bar.time, shift) as UTCTimestamp,
          open: bar.open,
          high: bar.high,
          low: bar.low,
          close: bar.close,
        })),
      );
      volume.setData(
        bars.map((bar) => ({
          time: toChartTime(bar.time, shift) as UTCTimestamp,
          value: bar.volume,
          color: bar.close >= bar.open ? "rgba(46, 189, 133, 0.45)" : "rgba(246, 70, 93, 0.45)",
        })),
      );

      setHasBars(bars.length > 0);
      setSparse(bars.length > 0 && bars.length < 3);
      if (!bars.length) {
        painted = false;
        lastWindow = null;
        return;
      }
      // Bars are right-anchored like the reference terminal, so a fresh page
      // with two trades shows two candles at the right edge instead of two
      // giants stretched across the panel.
      const newest = bars[bars.length - 1].time;
      if (!painted || newest !== lastWindow) {
        try {
          chart.timeScale().scrollToRealTime();
        } catch {
          // Disposed while the flush was queued.
        }
        painted = true;
      }
      lastWindow = newest;
    });

    return unsubscribe;
  }, [interval, subscribeBars]);

  return (
    <div className="panel chart-panel">
      <div className="panel-head">
        <h2>
          Chart
          {historyCount > 0 ? (
            <span className="small muted"> · history {historyCount}</span>
          ) : historyError ? (
            <span className="small muted"> · history unavailable</span>
          ) : null}
        </h2>
        <IntervalToggle />
      </div>
      <div className="chart-wrap">
        <div ref={containerRef} className="chart-container" />
        {hasBars ? (
          sparse ? (
            <div className="chart-hint muted small">
              Sparse live trades — switch to a shorter interval or wait for more prints for a fuller
              candle series.
            </div>
          ) : null
        ) : (
          <div className="chart-empty">
            <span className="muted">Waiting for candles…</span>
            <span className="small muted">
              History loads from TDengine; live fills update the open bar.
            </span>
          </div>
        )}
      </div>
    </div>
  );
}

function IntervalToggle() {
  const { interval, setInterval_ } = useMarketFeed();
  return (
    <div className="interval-toggle" role="tablist" aria-label="Kline interval">
      {(["1s", "1m", "5m", "15m", "1h", "4h", "1d"] as const).map((option) => (
        <button
          key={option}
          type="button"
          className={option === interval ? "active" : ""}
          onClick={() => setInterval_(option)}
        >
          {option === "1h" ? "1H" : option === "4h" ? "4H" : option === "1d" ? "1D" : option}
        </button>
      ))}
    </div>
  );
}
