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
import type { BarInterval, Bar } from "../../lib/bars";
import { directionWord, moveTabFocus } from "../../lib/a11y";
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
  const [contractBars, setContractBars] = useState<Bar[]>([]);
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
    setContractBars([]);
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
      setContractBars(bars.slice(-20));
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
  const underlyingRecent = underlyingSamples.slice(-20);
  const latestContract = contractBars[contractBars.length - 1] ?? null;
  const latestUnderlying = underlyingRecent[underlyingRecent.length - 1] ?? null;
  const previousUnderlying = underlyingRecent[underlyingRecent.length - 2] ?? null;
  const contractDirection = latestContract
    ? directionWord(latestContract.open, latestContract.close)
    : null;
  const underlyingDirection =
    latestUnderlying && previousUnderlying
      ? directionWord(previousUnderlying.value, latestUnderlying.value)
      : null;
  const contractFormatValue = (value: number) =>
    Number.isFinite(value)
      ? value.toFixed(Math.max(contractFormat.precision, 2))
      : "—";
  const contractHigh = contractBars.length
    ? Math.max(...contractBars.map((bar) => bar.high))
    : null;
  const contractLow = contractBars.length
    ? Math.min(...contractBars.map((bar) => bar.low))
    : null;
  const underlyingHigh = underlyingRecent.length
    ? Math.max(...underlyingRecent.map((sample) => sample.value))
    : null;
  const underlyingLow = underlyingRecent.length
    ? Math.min(...underlyingRecent.map((sample) => sample.value))
    : null;
  const chartSummary =
    mode === "contract"
      ? latestContract
        ? `${symbol ?? "Contract"} ${interval} contract candlestick chart. Latest bar open ${contractFormatValue(latestContract.open)}, high ${contractFormatValue(latestContract.high)}, low ${contractFormatValue(latestContract.low)}, close ${contractFormatValue(latestContract.close)}, direction ${contractDirection}, range high ${contractFormatValue(contractHigh ?? 0)}, range low ${contractFormatValue(contractLow ?? 0)}. Use the chart data table for recent bars.`
        : `${symbol ?? "Contract"} ${interval} contract candlestick chart waiting for contract trades. Use the chart data table for loaded bars.`
      : latestUnderlying
        ? `Underlying ${symbol ?? "contract"} ${indexAvailable ? "live index" : "index unavailable"} chart with ${underlyingRecent.length} recent samples. Latest ${underlyingLatestValue(latestUnderlying.value)}, direction ${underlyingDirection ?? "Flat"}, range high ${underlyingLatestValue(underlyingHigh ?? latestUnderlying.value)}, range low ${underlyingLatestValue(underlyingLow ?? latestUnderlying.value)}.`
        : `Underlying ${symbol ?? "contract"} chart waiting for a fresh mark.`;
  const chartPanelId = "options-chart-region";

  return (
    <div className="panel options-chart-panel">
      <div className="panel-head options-chart-head">
        <div className="options-view-tabs" role="tablist" aria-label="Chart mode">
          {(["contract", "underlying"] as const).map((value, index) => (
            <button
              key={value}
              id={`options-chart-mode-${value}`}
              type="button"
              role="tab"
              aria-selected={mode === value}
              aria-controls={chartPanelId}
              tabIndex={mode === value ? 0 : -1}
              className={mode === value ? "active" : ""}
              onClick={() => setMode(value)}
              onKeyDown={(event) =>
                moveTabFocus(event, index, 2, (next) =>
                  setMode(next === 0 ? "contract" : "underlying"),
                )
              }
            >
              {value === "contract" ? "Contract" : "Underlying"}
            </button>
          ))}
        </div>
        <div className="options-chart-tools">
          {mode === "contract" ? (
            <div className="interval-toggle" role="tablist" aria-label="Contract interval">
              {(["1s", "1m"] as const).map((value, index) => (
                <button
                  key={value}
                  id={`options-chart-interval-${value}`}
                  type="button"
                  role="tab"
                  aria-selected={value === interval}
                  aria-controls={chartPanelId}
                  tabIndex={value === interval ? 0 : -1}
                  className={value === interval ? "active" : ""}
                  onClick={() => setInterval(value)}
                  onKeyDown={(event) =>
                    moveTabFocus(event, index, 2, (next) =>
                      setInterval(next === 0 ? "1s" : "1m"),
                    )
                  }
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
      <div
        className="options-chart-summary muted small"
        id="options-chart-summary"
      >
        {mode === "contract" ? (
          latestContract ? (
            <>
              Last {contractFormatValue(latestContract.close)} ·{" "}
              <span data-direction={contractDirection?.toLowerCase()}>
                {contractDirection}
              </span>{" "}
              · range {contractFormatValue(contractLow ?? latestContract.low)}–
              {contractFormatValue(contractHigh ?? latestContract.high)}
            </>
          ) : (
            "No contract bars yet."
          )
        ) : latestUnderlying ? (
          <>
            Last {underlyingLatestValue(latestUnderlying.value)} ·{" "}
            <span data-direction={underlyingDirection?.toLowerCase()}>
              {underlyingDirection ?? "Flat"}
            </span>{" "}
            · range {underlyingLatestValue(underlyingLow ?? latestUnderlying.value)}–
            {underlyingLatestValue(underlyingHigh ?? latestUnderlying.value)}
          </>
        ) : (
          "No underlying samples yet."
        )}
      </div>
      <div
        className="chart-wrap options-chart-wrap"
        id={chartPanelId}
        role="region"
        aria-label="Options chart"
      >
        <div
          ref={containerRef}
          className="chart-container"
          role="img"
          tabIndex={0}
          aria-label={chartSummary}
          aria-describedby="options-chart-summary"
          data-chart-direction={
            mode === "contract"
              ? contractDirection?.toLowerCase()
              : underlyingDirection?.toLowerCase()
          }
        />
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
      <details className="chart-data-details">
        <summary>Chart data table</summary>
        <div className="chart-data-scroll">
          {mode === "contract" ? (
            contractBars.length > 0 ? (
              <table className="chart-data-table">
                <thead>
                  <tr>
                    <th scope="col">Time</th>
                    <th scope="col" className="num">Open</th>
                    <th scope="col" className="num">High</th>
                    <th scope="col" className="num">Low</th>
                    <th scope="col" className="num">Close</th>
                  </tr>
                </thead>
                <tbody>
                  {[...contractBars].reverse().map((bar) => (
                    <tr key={bar.time}>
                      <td className="mono">{formatChartTime(toChartTime(bar.time, localChartShiftSeconds()) as Time)}</td>
                      <td className="num mono">{contractFormatValue(bar.open)}</td>
                      <td className="num mono">{contractFormatValue(bar.high)}</td>
                      <td className="num mono">{contractFormatValue(bar.low)}</td>
                      <td className="num mono">{contractFormatValue(bar.close)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            ) : (
              <div className="muted small chart-data-empty">No contract bars yet.</div>
            )
          ) : underlyingRecent.length > 0 ? (
            <table className="chart-data-table">
              <thead>
                <tr>
                  <th scope="col">Time</th>
                  <th scope="col" className="num">Underlying</th>
                </tr>
              </thead>
              <tbody>
                {[...underlyingRecent].reverse().map((sample) => (
                  <tr key={`${sample.time}:${sample.value}`}>
                    <td className="mono">
                      {formatChartTime(toChartTime(sample.time, localChartShiftSeconds()) as Time)}
                    </td>
                    <td className="num mono">{underlyingLatestValue(sample.value)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          ) : (
            <div className="muted small chart-data-empty">No underlying samples yet.</div>
          )}
        </div>
      </details>
    </div>
  );
}

function underlyingLatestValue(value: number): string {
  return Number.isFinite(value) ? value.toFixed(2) : "—";
}
