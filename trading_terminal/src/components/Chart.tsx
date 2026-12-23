// Candlestick + volume chart on lightweight-charts v5 (the same library the
// market-data system's page embeds).
//
// Bars arrive pre-aggregated from the feed provider (tape first, server kline
// frames layered on top), so this component only paints: create the chart once
// and call `setData` with the whole series on every flush. `setData` instead of
// `update` removes the out-of-order/`Cannot update oldest data` class of errors,
// and switching symbol or interval simply yields a new array.
//
// Optional MA/EMA/BOLL/VWAP overlays are pure calculations over the same bars;
// enabled overlays are remembered in localStorage. The mark/index lines stay
// independent of the price scale via a custom autoscale range. A recent-bars
// data overlay provides a non-canvas alternative for keyboard/screen-reader
// access, and fullscreen mode keeps chart controls available without losing the
// selected interval, overlays or live feed.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  CandlestickSeries,
  ColorType,
  HistogramSeries,
  LineSeries,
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
import { directionWord, moveTabFocus } from "../lib/a11y";
import type { Bar } from "../lib/bars";
import { chartPriceFormat, type ChartPriceFormat } from "../lib/chartPrice";
import { formatAmountCompact } from "../lib/format";
import {
  BOLL_MULTIPLIER,
  BOLL_PERIOD,
  CHART_INDICATOR_KEYS,
  CHART_INDICATOR_META,
  EMA_PERIODS,
  MA_PERIODS,
  bollinger,
  emaPair,
  movingAveragePair,
  toggleChartIndicator,
  vwap,
  type ChartIndicatorKey,
  type IndicatorPoint,
} from "../lib/indicators";
import {
  readStoredChartIndicators,
  writeStoredChartIndicators,
} from "../lib/persistence";
import {
  formatChartTick,
  formatChartTime,
  formatLocalDateTime,
  localChartShiftSeconds,
  toChartTime,
} from "../lib/time";

interface Props {
  /** Engine SymbolConfig.price_tick (the order book's price increment). */
  priceTick?: string | null;
  /** Engine SymbolConfig.price_decimals (fallback when tick is unavailable). */
  priceDecimals?: number | null;
}

interface OverlaySeries {
  maShort: ISeriesApi<"Line">;
  maLong: ISeriesApi<"Line">;
  emaShort: ISeriesApi<"Line">;
  emaLong: ISeriesApi<"Line">;
  bollMiddle: ISeriesApi<"Line">;
  bollUpper: ISeriesApi<"Line">;
  bollLower: ISeriesApi<"Line">;
  vwap: ISeriesApi<"Line">;
}

const DATA_ROWS = 50;
const CHART_INTERVALS = ["1s", "1m", "5m", "15m", "30m", "1h", "4h", "1d"] as const;

function sameBar(left: Bar, right: Bar): boolean {
  return (
    left.time === right.time &&
    left.open === right.open &&
    left.high === right.high &&
    left.low === right.low &&
    left.close === right.close &&
    left.volume === right.volume
  );
}

function formatLegendVolume(value: number): string {
  if (!Number.isFinite(value)) return "—";
  return formatAmountCompact(value.toFixed(8), 2);
}

function BarDataOverlay({
  bars,
  open,
  onClose,
}: {
  bars: Bar[];
  open: boolean;
  onClose: () => void;
}) {
  if (!open) return null;
  return (
    <div
      className="chart-data-overlay"
      id="chart-data-overlay"
      role="region"
      aria-label="Recent chart bars"
      data-chart-data="open"
    >
      <div className="chart-data-head">
        <strong>Recent bars · newest first</strong>
        <button type="button" className="ghost" onClick={onClose}>
          Close
        </button>
      </div>
      <div className="chart-data-scroll">
        <table className="chart-data-table">
          <thead>
            <tr>
              <th scope="col">Time</th>
              <th scope="col" className="num">Open</th>
              <th scope="col" className="num">High</th>
              <th scope="col" className="num">Low</th>
              <th scope="col" className="num">Close</th>
              <th scope="col" className="num">Volume</th>
            </tr>
          </thead>
          <tbody>
            {bars.length === 0 ? (
              <tr>
                <td colSpan={6} className="empty small">
                  No bars have formed yet.
                </td>
              </tr>
            ) : (
              [...bars]
                .reverse()
                .slice(0, DATA_ROWS)
                .map((bar) => (
                  <tr key={bar.time}>
                    <td className="mono">{formatLocalDateTime(bar.time * 1_000)}</td>
                    <td className="num mono">{bar.open}</td>
                    <td className="num mono">{bar.high}</td>
                    <td className="num mono">{bar.low}</td>
                    <td className="num mono">{bar.close}</td>
                    <td className="num mono">{formatLegendVolume(bar.volume)}</td>
                  </tr>
                ))
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}

export function Chart({ priceTick = null, priceDecimals = null }: Props = {}) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<IChartApi | null>(null);
  const candlesRef = useRef<ISeriesApi<"Candlestick"> | null>(null);
  const volumeRef = useRef<ISeriesApi<"Histogram"> | null>(null);
  const overlaysRef = useRef<OverlaySeries | null>(null);
  const markLineRef = useRef<IPriceLine | null>(null);
  const indexLineRef = useRef<IPriceLine | null>(null);
  const markValueRef = useRef<number | null>(null);
  const indexValueRef = useRef<number | null>(null);
  // A dispose can race a queued flush or an effect cleanup. Every chart call
  // checks this guard; lightweight-charts throws "Object is disposed" for an
  // API call on a removed chart/series.
  const aliveRef = useRef(false);
  const barsNowRef = useRef<Bar[]>([]);
  const barsByChartTimeRef = useRef<Map<number, Bar>>(new Map());
  const paintOverlaysRef = useRef<(bars: Bar[], shift: number) => void>(() => {});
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
  const [indicators, setIndicators] = useState<ChartIndicatorKey[]>(
    readStoredChartIndicators,
  );
  const [fullscreen, setFullscreen] = useState(false);
  const [dataOpen, setDataOpen] = useState(false);
  const dataButtonRef = useRef<HTMLButtonElement | null>(null);
  const [lastBar, setLastBar] = useState<Bar | null>(null);
  const [hoverBar, setHoverBar] = useState<Bar | null>(null);
  const [dataBars, setDataBars] = useState<Bar[]>([]);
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

  // Remember enabled indicators across reloads; storage failures are ignored
  // by the persistence helper and leave this page session working.
  useEffect(() => {
    writeStoredChartIndicators(indicators);
  }, [indicators]);

  const closeData = useCallback(() => {
    setDataOpen(false);
    requestAnimationFrame(() => dataButtonRef.current?.focus({ preventScroll: true }));
  }, []);

  // Focus the data overlay when it opens so keyboard/screen-reader users land
  // inside the table and never lose their place when it closes.
  useEffect(() => {
    if (!dataOpen) return;
    const frame = requestAnimationFrame(() => {
      document
        .querySelector<HTMLElement>("#chart-data-overlay button")
        ?.focus({ preventScroll: true });
    });
    return () => cancelAnimationFrame(frame);
  }, [dataOpen]);

  // Escape exits the in-place fullscreen chart or data overlay without
  // closing dialogs it does not own (the global hotkey sheet handles its own
  // Escape).
  useEffect(() => {
    if (!fullscreen && !dataOpen) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (dataOpen) closeData();
      else setFullscreen(false);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [fullscreen, dataOpen, closeData]);

  // The data overlay subscribes to the same bars only while open, so a hidden
  // close table does not trigger React state updates at flush frequency.
  useEffect(() => {
    if (!dataOpen) return;
    return subscribeBars(interval, (bars) => setDataBars(bars.slice(-DATA_ROWS)));
  }, [dataOpen, interval, subscribeBars]);

  const paintOverlays = useCallback(
    (bars: Bar[], shift: number) => {
      const overlays = overlaysRef.current;
      if (!aliveRef.current || !overlays) return;
      const line = (points: IndicatorPoint[]) =>
        points.map((point) => ({
          time: toChartTime(point.time, shift) as UTCTimestamp,
          value: point.value,
        }));
      const active = new Set(indicators);
      if (active.has("ma")) {
        const pair = movingAveragePair(bars, MA_PERIODS);
        overlays.maShort.setData(line(pair.short));
        overlays.maLong.setData(line(pair.long));
      } else {
        overlays.maShort.setData([]);
        overlays.maLong.setData([]);
      }
      if (active.has("ema")) {
        const pair = emaPair(bars, EMA_PERIODS);
        overlays.emaShort.setData(line(pair.short));
        overlays.emaLong.setData(line(pair.long));
      } else {
        overlays.emaShort.setData([]);
        overlays.emaLong.setData([]);
      }
      if (active.has("boll")) {
        const bands = bollinger(bars, BOLL_PERIOD, BOLL_MULTIPLIER);
        overlays.bollMiddle.setData(line(bands.middle));
        overlays.bollUpper.setData(line(bands.upper));
        overlays.bollLower.setData(line(bands.lower));
      } else {
        overlays.bollMiddle.setData([]);
        overlays.bollUpper.setData([]);
        overlays.bollLower.setData([]);
      }
      overlays.vwap.setData(active.has("vwap") ? line(vwap(bars)) : []);
    },
    [indicators],
  );
  paintOverlaysRef.current = paintOverlays;

  // Repaint immediately when the trader toggles an overlay instead of waiting
  // for the next 100 ms feed flush.
  useEffect(() => {
    if (aliveRef.current) {
      paintOverlays(barsNowRef.current, localChartShiftSeconds());
    }
  }, [paintOverlays]);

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
      // range with the live mark/index so a line stays visible when it trades
      // outside the current bar range.
      autoscaleInfoProvider: (original: () => AutoscaleInfo | null) => {
        const info = original();
        if (!info || info.priceRange === null) return info;
        const values = [markValueRef.current, indexValueRef.current].filter(
          (value): value is number => value !== null,
        );
        if (values.length === 0) return info;
        return {
          ...info,
          priceRange: {
            minValue: Math.min(info.priceRange.minValue, ...values),
            maxValue: Math.max(info.priceRange.maxValue, ...values),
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

    const addLine = (
      color: string,
      lineWidth: 1 | 2 | 3 | 4 = 1,
      lineStyle: LineStyle = LineStyle.Solid,
    ) =>
      chart.addSeries(LineSeries, {
        color,
        lineWidth,
        lineStyle,
        priceFormat: priceFormatRef.current,
        priceLineVisible: false,
        lastValueVisible: false,
        crosshairMarkerVisible: false,
      });
    const overlays: OverlaySeries = {
      maShort: addLine("#f0b90b"),
      maLong: addLine("#4aa3ff"),
      emaShort: addLine("#c084fc"),
      emaLong: addLine("#fb923c"),
      bollMiddle: addLine("#94a3b8"),
      bollUpper: addLine("#818cf8", 1, LineStyle.Dotted),
      bollLower: addLine("#818cf8", 1, LineStyle.Dotted),
      vwap: addLine("#2dd4bf", 2),
    };

    chart.subscribeCrosshairMove((param) => {
      if (!aliveRef.current) return;
      if (typeof param.time === "number") {
        const bar = barsByChartTimeRef.current.get(param.time) ?? null;
        setHoverBar((current) => (current === bar ? current : bar));
      } else {
        setHoverBar(null);
      }
    });

    chartRef.current = chart;
    candlesRef.current = candles;
    volumeRef.current = volume;
    overlaysRef.current = overlays;

    return () => {
      aliveRef.current = false;
      chartRef.current = null;
      candlesRef.current = null;
      volumeRef.current = null;
      overlaysRef.current = null;
      try {
        chart.remove();
      } catch {
        // Already removed by the library's own teardown.
      }
    };
  }, []);

  // ---- keep the price axis and overlays on the active symbol's precision ----
  useEffect(() => {
    const candles = candlesRef.current;
    if (!aliveRef.current || !candles) return;
    candles.applyOptions({ priceFormat });
    const overlays = overlaysRef.current;
    if (overlays) {
      for (const series of Object.values(overlays)) {
        series.applyOptions({ priceFormat });
      }
    }
  }, [priceFormat]);

  // ---- mark/index lines (perp and delivery; the stream is silent for spot) ----
  useEffect(() => {
    const candles = candlesRef.current;
    if (!aliveRef.current || !candles) return;
    const removeLine = (line: IPriceLine | null) => {
      if (!line) return;
      try {
        candles.removePriceLine(line);
      } catch {
        // The chart was disposed between the effect and its cleanup.
      }
    };
    removeLine(markLineRef.current);
    removeLine(indexLineRef.current);
    markLineRef.current = null;
    indexLineRef.current = null;
    const mark = Number(markPrice?.p ?? 0);
    const index = Number(markPrice?.i ?? 0);
    const markValid = Number.isFinite(mark) && mark > 0;
    const indexValid = Number.isFinite(index) && index > 0;
    markValueRef.current = markValid ? mark : null;
    indexValueRef.current = indexValid ? index : null;
    if (markValid) {
      markLineRef.current = candles.createPriceLine({
        price: mark,
        color: "#f0b90b",
        lineWidth: 1,
        lineStyle: LineStyle.Dashed,
        axisLabelVisible: true,
        title: "Mark",
      });
    }
    if (indexValid && (!markValid || Math.abs(index - mark) > 1e-12)) {
      indexLineRef.current = candles.createPriceLine({
        price: index,
        color: "#4aa3ff",
        lineWidth: 1,
        lineStyle: LineStyle.Dotted,
        axisLabelVisible: true,
        title: "Index",
      });
    }
    return () => {
      if (!aliveRef.current) return;
      removeLine(markLineRef.current);
      removeLine(indexLineRef.current);
      markLineRef.current = null;
      indexLineRef.current = null;
    };
  }, [markPrice?.p, markPrice?.i]);

  // ---- follow the selected interval ----
  useEffect(() => {
    const chart = chartRef.current;
    const candles = candlesRef.current;
    const volume = volumeRef.current;
    if (!aliveRef.current || !chart || !candles || !volume) return;

    chart.timeScale().applyOptions({ secondsVisible: interval === "1s" });
    setHoverBar(null);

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
      barsNowRef.current = bars;
      const byTime = new Map<number, Bar>();
      for (const bar of bars) byTime.set(toChartTime(bar.time, shift), bar);
      barsByChartTimeRef.current = byTime;
      paintOverlaysRef.current(bars, shift);
      const newest = bars[bars.length - 1] ?? null;
      if (newest) {
        setLastBar((current) =>
          current && sameBar(current, newest) ? current : { ...newest },
        );
      } else {
        setLastBar(null);
        setHoverBar(null);
      }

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
      const newestTime = bars[bars.length - 1].time;
      if (!painted || newestTime !== lastWindow) {
        try {
          chart.timeScale().scrollToRealTime();
        } catch {
          // Disposed while the flush was queued.
        }
        painted = true;
      }
      lastWindow = newestTime;
    });

    return unsubscribe;
  }, [interval, subscribeBars]);

  const legendBar = hoverBar ?? lastBar;
  const legendTone = legendBar
    ? legendBar.close >= legendBar.open
      ? "buy"
      : "sell"
    : "";
  const legendDirection = legendBar
    ? directionWord(legendBar.open, legendBar.close)
    : null;
  const precision = priceFormat.precision;
  const formatPrice = (value: number) =>
    Number.isFinite(value) ? value.toFixed(precision) : "—";
  const trend = legendBar
    ? legendBar.open > 0
      ? ((legendBar.close - legendBar.open) / legendBar.open) * 100
      : 0
    : 0;
  const trendText = Number.isFinite(trend) ? `${trend >= 0 ? "+" : ""}${trend.toFixed(2)}%` : "—";
  const summaryBars = barsNowRef.current;
  let summaryHigh = 0;
  let summaryLow = 0;
  for (const bar of summaryBars) {
    if (summaryHigh === 0 || bar.high > summaryHigh) summaryHigh = bar.high;
    if (summaryLow === 0 || bar.low < summaryLow) summaryLow = bar.low;
  }
  const activeOverlays = [
    indicators.includes("ma") ? `MA ${MA_PERIODS.short}/${MA_PERIODS.long}` : null,
    indicators.includes("ema") ? `EMA ${EMA_PERIODS.short}/${EMA_PERIODS.long}` : null,
    indicators.includes("boll") ? `BOLL ${BOLL_PERIOD}·${BOLL_MULTIPLIER}σ` : null,
    indicators.includes("vwap") ? "VWAP" : null,
  ].filter((value): value is string => value !== null);
  const chartSummary = legendBar
    ? `${feedSymbol?.base_asset ?? "Market"}/${feedSymbol?.quote_asset ?? ""} ${interval} candlestick chart. Latest bar ${formatLocalDateTime(legendBar.time * 1_000)}: open ${formatPrice(legendBar.open)}, high ${formatPrice(legendBar.high)}, low ${formatPrice(legendBar.low)}, close ${formatPrice(legendBar.close)}, direction ${legendDirection}, change ${trendText}, volume ${formatLegendVolume(legendBar.volume)}. Range high ${formatPrice(summaryHigh)}, range low ${formatPrice(summaryLow)}.${activeOverlays.length ? ` Active overlays: ${activeOverlays.join(", ")}.` : ""} Use the Data button for the recent OHLCV table.`
    : `${feedSymbol?.base_asset ?? "Market"}/${feedSymbol?.quote_asset ?? ""} ${interval} candlestick chart waiting for candles. Use the Data button for the recent OHLCV table.`;

  return (
    <div
      className={`panel chart-panel ${fullscreen ? "chart-fullscreen" : ""}`}
      data-chart-fullscreen={fullscreen ? "true" : undefined}
    >
      <div className="panel-head">
        <h2>
          Chart
          {historyCount > 0 ? (
            <span className="small muted"> · history {historyCount}</span>
          ) : historyError ? (
            <span className="small muted"> · history unavailable</span>
          ) : null}
        </h2>
        <div className="chart-tools">
          <div className="chart-indicators" role="group" aria-label="Chart indicators">
            {CHART_INDICATOR_KEYS.map((key) => {
              const meta = CHART_INDICATOR_META[key];
              const active = indicators.includes(key);
              return (
                <button
                  key={key}
                  type="button"
                  className={active ? "active" : ""}
                  aria-pressed={active}
                  title={meta.title}
                  data-indicator={key}
                  onClick={() =>
                    setIndicators((current) => toggleChartIndicator(current, key))
                  }
                >
                  {meta.label}
                </button>
              );
            })}
          </div>
          <IntervalToggle />
          <button
            ref={dataButtonRef}
            type="button"
            className={`chart-tool-button ${dataOpen ? "active" : ""}`}
            aria-pressed={dataOpen}
            aria-controls="chart-data-overlay"
            aria-expanded={dataOpen}
            title="Show recent chart bars as a table"
            onClick={() => {
              if (dataOpen) closeData();
              else setDataOpen(true);
            }}
          >
            Data
          </button>
          <button
            type="button"
            className={`chart-tool-button ${fullscreen ? "active" : ""}`}
            aria-pressed={fullscreen}
            title={fullscreen ? "Exit fullscreen chart" : "Fullscreen chart"}
            aria-label={fullscreen ? "Exit fullscreen chart" : "Fullscreen chart"}
            onClick={() => setFullscreen((value) => !value)}
          >
            {fullscreen ? "Exit" : "⛶"}
          </button>
        </div>
      </div>
      <div className="chart-wrap" id="chart-region" role="region" aria-label="Candlestick chart">
        <div
          ref={containerRef}
          className="chart-container"
          role="img"
          tabIndex={0}
          aria-label={chartSummary}
          data-chart-direction={legendDirection?.toLowerCase()}
        />
        {legendBar ? (
          <div className="chart-legend" aria-hidden="true">
            <span className="chart-legend-time">
              {formatLocalDateTime(legendBar.time * 1_000)}
            </span>
            <span>O <strong>{formatPrice(legendBar.open)}</strong></span>
            <span>H <strong>{formatPrice(legendBar.high)}</strong></span>
            <span>L <strong>{formatPrice(legendBar.low)}</strong></span>
            <span>C <strong className={legendTone}>{formatPrice(legendBar.close)}</strong></span>
            <span className={legendTone}>
              {legendDirection} {trendText}
            </span>
            <span>V <strong>{formatLegendVolume(legendBar.volume)}</strong></span>
            {indicators.includes("ma") ? (
              <span className="chart-legend-indicator ma">
                MA {MA_PERIODS.short}/{MA_PERIODS.long}
              </span>
            ) : null}
            {indicators.includes("ema") ? (
              <span className="chart-legend-indicator ema">
                EMA {EMA_PERIODS.short}/{EMA_PERIODS.long}
              </span>
            ) : null}
            {indicators.includes("boll") ? (
              <span className="chart-legend-indicator boll">
                BOLL {BOLL_PERIOD}·{BOLL_MULTIPLIER}σ
              </span>
            ) : null}
            {indicators.includes("vwap") ? (
              <span className="chart-legend-indicator vwap">VWAP</span>
            ) : null}
          </div>
        ) : null}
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
        <BarDataOverlay
          bars={dataBars}
          open={dataOpen}
          onClose={closeData}
        />
      </div>
    </div>
  );
}

function IntervalToggle() {
  const { interval, setInterval_ } = useMarketFeed();
  return (
    <div className="interval-toggle" role="tablist" aria-label="Kline interval">
      {CHART_INTERVALS.map((option, index) => (
        <button
          key={option}
          id={`chart-interval-tab-${option}`}
          type="button"
          role="tab"
          aria-selected={option === interval}
          aria-controls="chart-region"
          tabIndex={option === interval ? 0 : -1}
          className={option === interval ? "active" : ""}
          onClick={() => setInterval_(option)}
          onKeyDown={(event) =>
            moveTabFocus(event, index, CHART_INTERVALS.length, (next) =>
              setInterval_(CHART_INTERVALS[next]),
            )
          }
        >
          {option === "1h" ? "1H" : option === "4h" ? "4H" : option === "1d" ? "1D" : option}
        </button>
      ))}
    </div>
  );
}
