// Candlestick chart for the Spot Grid workspace.
//
// Reuses the terminal's lightweight-charts setup, price formatting and local
// time-axis helpers. Grid levels and risk exits are drawn as price lines so
// the live chart doubles as the range preview from the create ticket.

import { useEffect, useRef } from "react";
import {
  CandlestickSeries,
  ColorType,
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
import type { Bar } from "../../lib/bars";
import { chartPriceFormat } from "../../lib/chartPrice";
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

interface Props {
  bars: Bar[];
  priceTick?: string | null;
  priceDecimals?: number | null;
  lines: GridChartLine[];
}

export function GridPriceChart({ bars, priceTick, priceDecimals, lines }: Props) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<IChartApi | null>(null);
  const seriesRef = useRef<ISeriesApi<"Candlestick"> | null>(null);
  const priceLinesRef = useRef<IPriceLine[]>([]);
  const priceFormat = chartPriceFormat(priceTick, priceDecimals);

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
        secondsVisible: false,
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
    chartRef.current = chart;
    seriesRef.current = series;
    priceLinesRef.current = [];
    return () => {
      chartRef.current = null;
      seriesRef.current = null;
      priceLinesRef.current = [];
      try {
        chart.remove();
      } catch {
        // Already removed by the library's own teardown.
      }
    };
    // The chart is created once and updated in place by the effects below.
  }, []);

  useEffect(() => {
    const series = seriesRef.current;
    if (!series) return;
    series.applyOptions({ priceFormat });
  }, [priceFormat]);

  useEffect(() => {
    const chart = chartRef.current;
    const series = seriesRef.current;
    if (!chart || !series) return;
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
    // Focus on the recent six hours of 5m bars so a historical outlier does
    // not squash the active grid band at the bottom of the price scale.
    const visible = 72;
    if (bars.length > visible) {
      chart.timeScale().setVisibleLogicalRange({
        from: bars.length - visible,
        to: bars.length,
      });
    } else {
      chart.timeScale().fitContent();
    }
  }, [bars]);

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
        (line) =>
          line.axisLabelVisible && Number.isFinite(line.price) && line.price > 0,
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
  }, [lines]);

  return <div ref={containerRef} className="grid-chart-canvas" />;
}
