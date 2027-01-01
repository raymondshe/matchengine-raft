// Candlestick chart for the Spot Grid workspace.
//
// Reuses the terminal's lightweight-charts setup, price formatting and local
// time-axis helpers. Grid levels and risk exits are drawn as price lines; the
// lower/upper band edges are also draggable (or keyboard-nudgeable) so the
// live chart doubles as interactive range controls for the create ticket.

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
} from "react";
import {
  CandlestickSeries,
  ColorType,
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
import type { Bar, BarInterval } from "../../lib/bars";
import { chartPriceFormat } from "../../lib/chartPrice";
import {
  barChangeKind,
  fullIndicatorState,
  updateIndicatorState,
  type BarChange,
  type IndicatorState,
} from "../../lib/chartSeries";
import type { ChartIndicatorKey, IndicatorPoint } from "../../lib/indicators";
import { adjustGridRange, formatGridPrice, nudgeGridRange } from "../../lib/grid";
import {
  formatChartTick,
  formatChartTime,
  localChartShiftSeconds,
  toChartTime,
} from "../../lib/time";

export interface GridChartLine {
  price: number;
  color: string;
  title?: string;
  axisLabelVisible?: boolean;
  dashed?: boolean;
  dotted?: boolean;
  width?: 1 | 2;
}

export interface GridChartRange {
  lower: number;
  upper: number;
  tick: string;
  decimals: number;
}

interface GridIndicatorSeries {
  maShort: ISeriesApi<"Line">;
  maLong: ISeriesApi<"Line">;
  emaShort: ISeriesApi<"Line">;
  emaLong: ISeriesApi<"Line">;
  bollMiddle: ISeriesApi<"Line">;
  bollUpper: ISeriesApi<"Line">;
  bollLower: ISeriesApi<"Line">;
  vwap: ISeriesApi<"Line">;
}

interface Props {
  bars: Bar[];
  interval: BarInterval;
  priceTick?: string | null;
  priceDecimals?: number | null;
  indicators: readonly ChartIndicatorKey[];
  lines: GridChartLine[];
  range?: GridChartRange | null;
  onRangeChange?: (edge: "lower" | "upper", text: string) => void;
}

export function GridPriceChart({
  bars,
  interval,
  priceTick,
  priceDecimals,
  indicators,
  lines,
  range = null,
  onRangeChange,
}: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<IChartApi | null>(null);
  const seriesRef = useRef<ISeriesApi<"Candlestick"> | null>(null);
  const indicatorSeriesRef = useRef<GridIndicatorSeries | null>(null);
  const priceLinesRef = useRef<IPriceLine[]>([]);
  const indicatorStateRef = useRef<IndicatorState>({});
  const previousBarsRef = useRef<Bar[]>([]);
  const lastIntervalRef = useRef<BarInterval | null>(null);
  const lastShiftRef = useRef<number | null>(null);
  const lastWindowRef = useRef<number | null>(null);
  const lastIndicatorsKeyRef = useRef<string | null>(null);
  const priceFormat = chartPriceFormat(priceTick, priceDecimals);
  const rangeRef = useRef<GridChartRange | null>(range);
  rangeRef.current = range;
  const onRangeChangeRef = useRef(onRangeChange);
  onRangeChangeRef.current = onRangeChange;
  const barsRef = useRef(bars);
  barsRef.current = bars;
  const dragEdgeRef = useRef<"lower" | "upper" | null>(null);
  const [positions, setPositions] = useState<{ lower: number | null; upper: number | null }>({
    lower: null,
    upper: null,
  });

  const reposition = useCallback(() => {
    const series = seriesRef.current;
    const current = rangeRef.current;
    if (!series || !current) {
      setPositions((previous) =>
        previous.lower === null && previous.upper === null
          ? previous
          : { lower: null, upper: null },
      );
      return;
    }
    const lowerCoord = series.priceToCoordinate(current.lower);
    const upperCoord = series.priceToCoordinate(current.upper);
    const lower = typeof lowerCoord === "number" && Number.isFinite(lowerCoord) ? lowerCoord : null;
    const upper = typeof upperCoord === "number" && Number.isFinite(upperCoord) ? upperCoord : null;
    setPositions((previous) =>
      previous.lower === lower && previous.upper === upper ? previous : { lower, upper },
    );
  }, []);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    const chart = createChart(container, {
      autoSize: true,
      layout: {
        background: { type: ColorType.Solid, color: "transparent" },
        textColor: "#848e9c",
        fontSize: 11,
        attributionLogo: true,
      },
      grid: {
        vertLines: { color: "rgba(43, 49, 57, 0.55)" },
        horzLines: { color: "rgba(43, 49, 57, 0.55)" },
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
    const series = chart.addSeries(CandlestickSeries, {
      upColor: "#0ecb81",
      downColor: "#f6465d",
      borderUpColor: "#0ecb81",
      borderDownColor: "#f6465d",
      wickUpColor: "#0ecb81",
      wickDownColor: "#f6465d",
      priceFormat,
      priceLineVisible: false,
      lastValueVisible: true,
    });
    const addIndicatorLine = (
      color: string,
      lineWidth: 1 | 2 = 1,
      lineStyle: LineStyle = LineStyle.Solid,
    ) =>
      chart.addSeries(LineSeries, {
        color,
        lineWidth,
        lineStyle,
        priceFormat,
        priceLineVisible: false,
        lastValueVisible: false,
        crosshairMarkerVisible: false,
      });
    const indicatorSeries: GridIndicatorSeries = {
      maShort: addIndicatorLine("#f0b90b"),
      maLong: addIndicatorLine("#4aa3ff"),
      emaShort: addIndicatorLine("#c084fc"),
      emaLong: addIndicatorLine("#fb923c"),
      bollMiddle: addIndicatorLine("#94a3b8"),
      bollUpper: addIndicatorLine("#818cf8", 1, LineStyle.Dotted),
      bollLower: addIndicatorLine("#818cf8", 1, LineStyle.Dotted),
      vwap: addIndicatorLine("#2dd4bf", 2),
    };
    chartRef.current = chart;
    seriesRef.current = series;
    indicatorSeriesRef.current = indicatorSeries;
    priceLinesRef.current = [];
    chart.timeScale().subscribeVisibleLogicalRangeChange(reposition);
    return () => {
      chartRef.current = null;
      seriesRef.current = null;
      indicatorSeriesRef.current = null;
      priceLinesRef.current = [];
      try {
        chart.remove();
      } catch {
        // Already removed by the library's own teardown.
      }
    };
    // The chart is created once and updated in place by the effects below.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Tail/appended bar updates touch only the newest overlay point; an
  // interval switch or indicator toggle rebuilds the enabled overlays.
  const applyIndicatorState = useCallback(
    (
      previous: IndicatorState,
      next: IndicatorState,
      change: BarChange,
      shift: number,
    ) => {
      const overlays = indicatorSeriesRef.current;
      if (!overlays) return;
      const line = (point: IndicatorPoint) => ({
        time: toChartTime(point.time, shift) as UTCTimestamp,
        value: point.value,
      });
      const write = (
        series: ISeriesApi<"Line">,
        before: IndicatorPoint[] | undefined,
        after: IndicatorPoint[] | undefined,
      ) => {
        const previousPoints = before ?? [];
        const nextPoints = after ?? [];
        if (nextPoints.length === 0) {
          if (previousPoints.length > 0) series.setData([]);
          return;
        }
        if (change === "tail" && nextPoints.length === previousPoints.length) {
          const last = nextPoints[nextPoints.length - 1];
          const old = previousPoints[previousPoints.length - 1];
          if (!old || last.time !== old.time || last.value !== old.value) {
            series.update(line(last));
          }
          return;
        }
        if (change === "append" && nextPoints.length === previousPoints.length + 1) {
          series.update(line(nextPoints[nextPoints.length - 1]));
          return;
        }
        series.setData(nextPoints.map(line));
      };
      write(overlays.maShort, previous.ma?.short, next.ma?.short);
      write(overlays.maLong, previous.ma?.long, next.ma?.long);
      write(overlays.emaShort, previous.ema?.short, next.ema?.short);
      write(overlays.emaLong, previous.ema?.long, next.ema?.long);
      write(overlays.bollMiddle, previous.boll?.middle, next.boll?.middle);
      write(overlays.bollUpper, previous.boll?.upper, next.boll?.upper);
      write(overlays.bollLower, previous.boll?.lower, next.boll?.lower);
      write(overlays.vwap, previous.vwap, next.vwap);
    },
    [],
  );

  useEffect(() => {
    const chart = chartRef.current;
    if (!chart) return;
    chart.timeScale().applyOptions({ secondsVisible: interval === "1s" });
  }, [interval]);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    const observer = new ResizeObserver(() => reposition());
    observer.observe(container);
    return () => observer.disconnect();
  }, [reposition]);

  useEffect(() => {
    const series = seriesRef.current;
    if (!series) return;
    series.applyOptions({ priceFormat });
    const indicatorSeries = indicatorSeriesRef.current;
    if (indicatorSeries) {
      for (const line of Object.values(indicatorSeries)) {
        line.applyOptions({ priceFormat });
      }
    }
  }, [priceFormat]);

  useEffect(() => {
    const chart = chartRef.current;
    const series = seriesRef.current;
    if (!chart || !series) return;
    const shift = localChartShiftSeconds();
    const intervalChanged = lastIntervalRef.current !== interval;
    const shiftChanged = lastShiftRef.current !== shift;
    const previous = previousBarsRef.current;
    const change: BarChange =
      intervalChanged || shiftChanged
        ? "replace"
        : barChangeKind(previous, bars);
    const indicatorsKey = indicators.join(",");
    const indicatorsChanged = lastIndicatorsKeyRef.current !== indicatorsKey;
    lastIntervalRef.current = interval;
    lastShiftRef.current = shift;
    lastIndicatorsKeyRef.current = indicatorsKey;
    if (change === "none" && !indicatorsChanged) return;

    if (change === "replace") {
      series.setData(
        bars.map((bar) => ({
          time: toChartTime(bar.time, shift) as UTCTimestamp,
          open: bar.open,
          high: bar.high,
          low: bar.low,
          close: bar.close,
        })),
      );
      // Focus on the most recent 72 bars so a historical outlier does not
      // squash the active grid band at the bottom of the price scale.
      const visible = 72;
      if (bars.length > visible) {
        chart.timeScale().setVisibleLogicalRange({
          from: bars.length - visible,
          to: bars.length,
        });
      } else {
        chart.timeScale().fitContent();
      }
      lastWindowRef.current = bars.length > 0 ? bars[bars.length - 1].time : null;
    } else if (change !== "none") {
      const last = bars[bars.length - 1];
      if (last) {
        series.update({
          time: toChartTime(last.time, shift) as UTCTimestamp,
          open: last.open,
          high: last.high,
          low: last.low,
          close: last.close,
        });
        if (last.time !== lastWindowRef.current) {
          try {
            chart.timeScale().scrollToRealTime();
          } catch {
            // Disposed while the flush was queued.
          }
          lastWindowRef.current = last.time;
        }
      }
    }

    if (change !== "none" || indicatorsChanged) {
      const previousState = indicatorStateRef.current;
      const indicatorChange: Exclude<BarChange, "none"> =
        (change === "tail" || change === "append") && !indicatorsChanged
          ? change
          : "replace";
      const nextState =
        indicatorChange === "replace"
          ? fullIndicatorState(bars, indicators)
          : updateIndicatorState(previousState, bars, indicatorChange, indicators);
      applyIndicatorState(previousState, nextState, indicatorChange, shift);
      indicatorStateRef.current = nextState;
    }
    previousBarsRef.current = bars;
    reposition();
  }, [bars, indicators, interval, applyIndicatorState, reposition]);

  useEffect(() => {
    const series = seriesRef.current;
    if (!series) return;
    for (const line of priceLinesRef.current) {
      try {
        series.removePriceLine(line);
      } catch {
        // Chart disposed between updates.
      }
    }
    priceLinesRef.current = [];
    for (const line of lines) {
      if (!Number.isFinite(line.price) || line.price <= 0) continue;
      priceLinesRef.current.push(
        series.createPriceLine({
          price: line.price,
          color: line.color,
          lineWidth: line.width ?? 1,
          lineStyle: line.dotted
            ? LineStyle.Dotted
            : line.dashed
              ? LineStyle.Dashed
              : LineStyle.Solid,
          axisLabelVisible: line.axisLabelVisible ?? false,
          title: line.title ?? "",
        }),
      );
    }
    const labelledPrices = lines
      .filter(
        (line) => line.axisLabelVisible && Number.isFinite(line.price) && line.price > 0,
      )
      .map((line) => line.price);
    if (labelledPrices.length > 0) {
      series.applyOptions({
        autoscaleInfoProvider: (original: () => AutoscaleInfo | null) => {
          const info = original();
          if (!info || !info.priceRange) {
            return {
              priceRange: {
                minValue: Math.min(...labelledPrices),
                maxValue: Math.max(...labelledPrices),
              },
            };
          }
          return {
            ...info,
            priceRange: {
              minValue: Math.min(info.priceRange.minValue, ...labelledPrices),
              maxValue: Math.max(info.priceRange.maxValue, ...labelledPrices),
            },
          };
        },
      });
    }
    reposition();
  }, [lines, reposition]);

  useEffect(() => {
    reposition();
  }, [range?.lower, range?.upper, reposition]);

  const fitRecent = () => {
    const chart = chartRef.current;
    if (!chart) return;
    const count = barsRef.current.length;
    if (count > 72) chart.timeScale().setVisibleLogicalRange({ from: count - 72, to: count });
    else chart.timeScale().fitContent();
    reposition();
  };

  const handlePointerDown = (edge: "lower" | "upper") => (event: PointerEvent<HTMLDivElement>) => {
    event.preventDefault();
    event.stopPropagation();
    event.currentTarget.focus();
    dragEdgeRef.current = edge;
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // Synthetic pointer events without capture support still drag below.
    }
  };

  const handlePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const edge = dragEdgeRef.current;
    const current = rangeRef.current;
    const series = seriesRef.current;
    const container = containerRef.current;
    if (!edge || !current || !series || !container) return;
    const rect = container.getBoundingClientRect();
    const price = series.coordinateToPrice(event.clientY - rect.top);
    if (price === null || !Number.isFinite(price)) return;
    const next = adjustGridRange(
      current.lower,
      current.upper,
      edge,
      price,
      current.tick,
      current.decimals,
    );
    if (!next) return;
    event.preventDefault();
    event.stopPropagation();
    onRangeChangeRef.current?.(edge, next[edge]);
  };

  const handlePointerUp = (event: PointerEvent<HTMLDivElement>) => {
    if (!dragEdgeRef.current) return;
    dragEdgeRef.current = null;
    try {
      event.currentTarget.releasePointerCapture(event.pointerId);
    } catch {
      // Capture may already be released.
    }
  };

  const handleKey = (edge: "lower" | "upper") => (event: KeyboardEvent<HTMLDivElement>) => {
    const current = rangeRef.current;
    if (!current) return;
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    event.preventDefault();
    const delta = event.key === "ArrowUp" ? 1 : -1;
    const next = nudgeGridRange(
      current.lower,
      current.upper,
      edge,
      delta,
      current.tick,
      current.decimals,
    );
    if (next) onRangeChangeRef.current?.(edge, next[edge]);
  };

  return (
    <div className="grid-chart-wrap">
      <div ref={containerRef} className="grid-chart-canvas" />
      {bars.length > 0 ? (
        <div className="grid-chart-controls">
          <button type="button" onClick={fitRecent} title="Reset zoom to recent bars">
            Fit
          </button>
        </div>
      ) : null}
      {range ? (
        <>
          {positions.lower !== null ? (
            <div
              className="grid-chart-handle lower"
              role="slider"
              tabIndex={0}
              aria-label="Lower grid price bound"
              aria-valuemin={0}
              aria-valuemax={range.upper}
              aria-valuenow={range.lower}
              style={{ top: `${positions.lower}px` }}
              onPointerDown={handlePointerDown("lower")}
              onPointerMove={handlePointerMove}
              onPointerUp={handlePointerUp}
              onPointerCancel={handlePointerUp}
              onKeyDown={handleKey("lower")}
            >
              <span>Lower {formatGridPrice(range.lower, range.decimals)}</span>
            </div>
          ) : null}
          {positions.upper !== null ? (
            <div
              className="grid-chart-handle upper"
              role="slider"
              tabIndex={0}
              aria-label="Upper grid price bound"
              aria-valuemin={range.lower}
              aria-valuemax={range.upper}
              aria-valuenow={range.upper}
              style={{ top: `${positions.upper}px` }}
              onPointerDown={handlePointerDown("upper")}
              onPointerMove={handlePointerMove}
              onPointerUp={handlePointerUp}
              onPointerCancel={handlePointerUp}
              onKeyDown={handleKey("upper")}
            >
              <span>Upper {formatGridPrice(range.upper, range.decimals)}</span>
            </div>
          ) : null}
        </>
      ) : null}
    </div>
  );
}
