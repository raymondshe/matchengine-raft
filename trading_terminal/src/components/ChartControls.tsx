// Shared chart toolbar controls used by the spot chart and the grid chart.
//
// The interval list and indicator metadata live in lib/bars and lib/indicators
// so both charts render the same presets and persist the same preferences.

import { moveTabFocus } from "../lib/a11y";
import { CHART_INTERVALS, chartIntervalLabel, type BarInterval } from "../lib/bars";
import {
  CHART_INDICATOR_KEYS,
  CHART_INDICATOR_META,
  toggleChartIndicator,
  type ChartIndicatorKey,
} from "../lib/indicators";

export function ChartIndicatorControls({
  indicators,
  onChange,
}: {
  indicators: readonly ChartIndicatorKey[];
  onChange: (next: ChartIndicatorKey[]) => void;
}) {
  return (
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
            onClick={() => onChange(toggleChartIndicator(indicators, key))}
          >
            {meta.label}
          </button>
        );
      })}
    </div>
  );
}

export function ChartIntervalToggle({
  interval,
  onChange,
  idPrefix = "chart",
}: {
  interval: BarInterval;
  onChange: (next: BarInterval) => void;
  idPrefix?: string;
}) {
  return (
    <div className="interval-toggle" role="tablist" aria-label="Kline interval">
      {CHART_INTERVALS.map((option, index) => (
        <button
          key={option}
          id={`${idPrefix}-interval-tab-${option}`}
          type="button"
          role="tab"
          aria-selected={option === interval}
          aria-controls={`${idPrefix}-region`}
          tabIndex={option === interval ? 0 : -1}
          className={option === interval ? "active" : ""}
          onClick={() => onChange(option)}
          onKeyDown={(event) =>
            moveTabFocus(event, index, CHART_INTERVALS.length, (next) =>
              onChange(CHART_INTERVALS[next]),
            )
          }
        >
          {chartIntervalLabel(option)}
        </button>
      ))}
    </div>
  );
}
