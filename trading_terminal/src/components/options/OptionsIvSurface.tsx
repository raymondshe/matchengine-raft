// Implied-volatility surface for the active options chain. A single expiry is
// rendered as a call/put smile; multiple expiries become a projected wireframe
// (strike × expiry × IV) with a mesh and a compact axis/legend.
//
// The terminal computes the surface from the live chain marks, so no extra BFF
// or pricer request is made while the options page is open.

import { useMemo, useState } from "react";
import { moveTabFocus } from "../../lib/a11y";
import type { OptionChainRow } from "../../lib/options";
import {
  buildIvSurface,
  type IvPoint,
  type IvRight,
  type IvSurfaceModel,
} from "../../lib/optionsStrategy";
import { expiryTabLabel, percent, usd } from "../../lib/optionFormat";

interface Props {
  rows: OptionChainRow[];
  expiry: number | "all";
  underlyingPrice: number | null;
}

const WIDTH = 560;
const HEIGHT = 250;
const PAD_LEFT = 36;
const PAD_RIGHT = 14;
const PAD_TOP = 18;
const PAD_BOTTOM = 34;
const PLOT_W = WIDTH - PAD_LEFT - PAD_RIGHT;
const PLOT_H = HEIGHT - PAD_TOP - PAD_BOTTOM;

function rightLabel(right: IvRight): string {
  return right === "call" ? "Calls" : right === "put" ? "Puts" : "Both";
}

function markerClass(right: "call" | "put"): string {
  return right === "call" ? "iv-call" : "iv-put";
}

function spotOrNull(value: number | null): number | null {
  return value !== null && Number.isFinite(value) && value > 0 ? value : null;
}

function strikeLabel(value: number): string {
  return value.toLocaleString("en-US", { maximumFractionDigits: 2 });
}

function SurfaceHeader({
  right,
  onRight,
  model,
}: {
  right: IvRight;
  onRight: (right: IvRight) => void;
  model: IvSurfaceModel;
}) {
  return (
    <div className="iv-surface-head">
      <div>
        <h2>IV surface</h2>
        <span className="muted small">
          {model.expiries.length === 1
            ? "one expiry · smile"
            : `${model.expiries.length} expiries · ${model.strikes.length} strikes`}
          {" · "}
          {percent(model.minIv, 2)}–{percent(model.maxIv, 2)}
        </span>
      </div>
      <div className="options-view-tabs" role="tablist" aria-label="IV surface right">
        {(["call", "put", "both"] as const).map((value, index) => (
          <button
            key={value}
            id={`iv-surface-tab-${value}`}
            type="button"
            role="tab"
            aria-selected={right === value}
            aria-controls="iv-surface-chart"
            tabIndex={right === value ? 0 : -1}
            className={right === value ? "active" : ""}
            onClick={() => onRight(value)}
            onKeyDown={(event) =>
              moveTabFocus(event, index, 3, (next) =>
                onRight((["call", "put", "both"] as const)[next]),
              )
            }
          >
            {rightLabel(value)}
          </button>
        ))}
      </div>
    </div>
  );
}

function IvSmile({
  model,
  underlying,
}: {
  model: IvSurfaceModel;
  underlying: number | null;
}) {
  const geometry = useMemo(() => {
    const lowStrike = model.strikes[0] ?? 0;
    const highStrike = model.strikes[model.strikes.length - 1] ?? lowStrike + 1;
    const strikeSpan = Math.max(highStrike - lowStrike, 1);
    const minIv = model.minIv;
    const maxIv = model.maxIv;
    const ivSpan = Math.max(maxIv - minIv, 0.0001);
    const x = (strike: number) =>
      PAD_LEFT + ((strike - lowStrike) / strikeSpan) * PLOT_W;
    const y = (iv: number) =>
      PAD_TOP + ((maxIv - iv) / ivSpan) * PLOT_H;
    const series = model.series.map((entry) => ({
      ...entry,
      path: entry.points
        .map(
          (point, index) =>
            `${index === 0 ? "M" : "L"}${x(point.strike).toFixed(2)},${y(point.iv).toFixed(2)}`,
        )
        .join(" "),
    }));
    const grid = [0, 0.25, 0.5, 0.75, 1].map((fraction) => ({
      value: maxIv - fraction * ivSpan,
      y: PAD_TOP + fraction * PLOT_H,
    }));
    return { lowStrike, highStrike, x, y, series, grid };
  }, [model]);

  const spot = spotOrNull(underlying);
  return (
    <div className="iv-chart-wrap">
      <svg
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        role="img"
        tabIndex={0}
        aria-label={`Implied volatility smile for ${model.series.length} series across ${model.strikes.length} strikes, IV ${percent(model.minIv, 2)} to ${percent(model.maxIv, 2)}`}
        aria-describedby="iv-surface-summary"
      >
        {geometry.grid.map((line) => (
          <g key={line.y}>
            <line
              x1={PAD_LEFT}
              y1={line.y}
              x2={WIDTH - PAD_RIGHT}
              y2={line.y}
              className="iv-grid"
            />
            <text x={PAD_LEFT - 5} y={line.y + 3} className="iv-axis-label" textAnchor="end">
              {percent(line.value, 1)}
            </text>
          </g>
        ))}
        {spot !== null && spot >= geometry.lowStrike && spot <= geometry.highStrike ? (
          <line
            x1={geometry.x(spot)}
            y1={PAD_TOP}
            x2={geometry.x(spot)}
            y2={HEIGHT - PAD_BOTTOM}
            className="strategy-underlying"
          />
        ) : null}
        {geometry.series.map((entry) => (
          <g key={`${entry.expiryTs}:${entry.right}`}>
            <path d={entry.path} className={`iv-smile ${markerClass(entry.right)}`} />
            {entry.points.map((point) => (
              <circle
                key={`${point.expiryTs}:${point.right}:${point.strike}`}
                cx={geometry.x(point.strike)}
                cy={geometry.y(point.iv)}
                r="2.3"
                className={`iv-point ${markerClass(point.right)}`}
              >
                <title>
                  {strikeLabel(point.strike)} {point.right} IV {percent(point.iv, 2)}
                </title>
              </circle>
            ))}
          </g>
        ))}
        {[geometry.lowStrike, (geometry.lowStrike + geometry.highStrike) / 2, geometry.highStrike].map(
          (strike) => (
            <text
              key={strike}
              x={geometry.x(strike)}
              y={HEIGHT - 7}
              className="iv-axis-label"
              textAnchor="middle"
            >
              {strikeLabel(strike)}
            </text>
          ),
        )}
        {spot !== null && spot >= geometry.lowStrike && spot <= geometry.highStrike ? (
          <text
            x={geometry.x(spot)}
            y={PAD_TOP - 5}
            className="strategy-underlying-label"
            textAnchor="middle"
          >
            S {usd(spot, 0)}
          </text>
        ) : null}
      </svg>
    </div>
  );
}

function IvWireframe({
  model,
  underlying,
}: {
  model: IvSurfaceModel;
  underlying: number | null;
}) {
  const geometry = useMemo(() => {
    const lowStrike = model.strikes[0] ?? 0;
    const highStrike = model.strikes[model.strikes.length - 1] ?? lowStrike + 1;
    const strikeSpan = Math.max(highStrike - lowStrike, 1);
    const baseTop = PAD_TOP + 50;
    const baseBottom = HEIGHT - PAD_BOTTOM;
    const baseSpan = Math.max(baseBottom - baseTop, 1);
    const ivSpan = Math.max(model.maxIv - model.minIv, 0.0001);
    const expiryIndex = new Map(model.expiries.map((expiry, index) => [expiry, index]));
    const x = (strike: number) =>
      PAD_LEFT + ((strike - lowStrike) / strikeSpan) * PLOT_W;
    const baseY = (expiry: number) => {
      const index = expiryIndex.get(expiry) ?? 0;
      const fraction =
        model.expiries.length <= 1 ? 0.5 : index / (model.expiries.length - 1);
      return baseBottom - fraction * baseSpan;
    };
    const y = (point: IvPoint) =>
      baseY(point.expiryTs) - ((point.iv - model.minIv) / ivSpan) * 54;
    const series = model.series.map((entry) => ({
      ...entry,
      projected: entry.points.map((point) => ({
        ...point,
        x: x(point.strike),
        y: y(point),
      })),
      path: entry.points
        .map(
          (point, index) =>
            `${index === 0 ? "M" : "L"}${x(point.strike).toFixed(2)},${y(point).toFixed(2)}`,
        )
        .join(" "),
    }));
    const pointByKey = new Map<string, IvPoint & { x: number; y: number }>();
    for (const entry of series) {
      for (const point of entry.projected) {
        pointByKey.set(`${point.expiryTs}:${point.right}:${point.strike}`, point);
      }
    }
    const columns: { right: "call" | "put"; path: string }[] = [];
    for (const right of ["call", "put"] as const) {
      for (const strike of model.strikes) {
        const points = model.expiries
          .map((expiry) => pointByKey.get(`${expiry}:${right}:${strike}`))
          .filter((point): point is IvPoint & { x: number; y: number } => Boolean(point));
        if (points.length < 2) continue;
        columns.push({
          right,
          path: points
            .map(
              (point, index) =>
                `${index === 0 ? "M" : "L"}${point.x.toFixed(2)},${point.y.toFixed(2)}`,
            )
            .join(" "),
        });
      }
    }
    return {
      lowStrike,
      highStrike,
      x,
      baseY,
      series,
      columns,
      strikes: model.strikes,
    };
  }, [model]);

  const spot = spotOrNull(underlying);
  return (
    <div className="iv-chart-wrap">
      <svg
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        role="img"
        tabIndex={0}
        aria-label={`Implied volatility surface across ${model.expiries.length} expiries and ${model.strikes.length} strikes, IV ${percent(model.minIv, 2)} to ${percent(model.maxIv, 2)}`}
        aria-describedby="iv-surface-summary"
      >
        {model.expiries.map((expiry) => (
          <g key={expiry}>
            <line
              x1={PAD_LEFT}
              y1={geometry.baseY(expiry)}
              x2={WIDTH - PAD_RIGHT}
              y2={geometry.baseY(expiry)}
              className="iv-grid"
            />
            <text
              x={PAD_LEFT - 5}
              y={geometry.baseY(expiry) + 3}
              className="iv-axis-label"
              textAnchor="end"
            >
              {expiryTabLabel(expiry)}
            </text>
          </g>
        ))}
        {geometry.columns.map((column, index) => (
          <path
            key={`${column.right}-${index}`}
            d={column.path}
            className={`iv-mesh ${markerClass(column.right)}`}
          />
        ))}
        {geometry.series.map((entry) => (
          <g key={`${entry.expiryTs}:${entry.right}`}>
            <path d={entry.path} className={`iv-smile ${markerClass(entry.right)}`} />
            {entry.projected.map((point) => (
              <circle
                key={`${point.expiryTs}:${point.right}:${point.strike}`}
                cx={point.x}
                cy={point.y}
                r="1.8"
                className={`iv-point ${markerClass(point.right)}`}
              >
                <title>
                  {expiryTabLabel(point.expiryTs)} {strikeLabel(point.strike)} {point.right} IV{" "}
                  {percent(point.iv, 2)}
                </title>
              </circle>
            ))}
          </g>
        ))}
        {spot !== null && spot >= geometry.lowStrike && spot <= geometry.highStrike ? (
          <line
            x1={geometry.x(spot)}
            y1={PAD_TOP}
            x2={geometry.x(spot)}
            y2={HEIGHT - PAD_BOTTOM}
            className="strategy-underlying"
          />
        ) : null}
        {[geometry.lowStrike, (geometry.lowStrike + geometry.highStrike) / 2, geometry.highStrike].map(
          (strike) => (
            <text
              key={strike}
              x={geometry.x(strike)}
              y={HEIGHT - 7}
              className="iv-axis-label"
              textAnchor="middle"
            >
              {strikeLabel(strike)}
            </text>
          ),
        )}
        <text x={WIDTH - PAD_RIGHT} y={PAD_TOP - 5} className="iv-axis-label" textAnchor="end">
          IV {percent(model.minIv, 1)}–{percent(model.maxIv, 1)}
        </text>
      </svg>
    </div>
  );
}

export function OptionsIvSurface({ rows, expiry, underlyingPrice }: Props) {
  const [right, setRight] = useState<IvRight>("call");
  const model = useMemo(
    () => buildIvSurface(rows, expiry, right),
    [rows, expiry, right],
  );

  return (
    <section className="panel options-iv-panel">
      <SurfaceHeader right={right} onRight={setRight} model={model} />
      <div
        id="iv-surface-chart"
        role="tabpanel"
        aria-label={`${rightLabel(right)} IV surface`}
      >
        {model.series.length === 0 ? (
          <div className="iv-surface-empty">
            No positive mark IV for this expiry yet. The surface fills as the pricer
            publishes marks.
          </div>
        ) : model.expiries.length === 1 ? (
          <IvSmile model={model} underlying={underlyingPrice} />
        ) : (
          <IvWireframe model={model} underlying={underlyingPrice} />
        )}
      </div>
      <div className="iv-surface-foot muted small" id="iv-surface-summary">
        <span>
          {model.series.reduce((sum, entry) => sum + entry.points.length, 0)} mark points
        </span>
        <span>
          ATM anchor{" "}
          {underlyingPrice && underlyingPrice > 0 ? usd(underlyingPrice, 0) : "—"}
        </span>
      </div>
    </section>
  );
}
