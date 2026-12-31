// Shared trading-bot widgets reused by the spot Grid workspace and available
// to the perpetual/delivery bot views as those ledgers gain grid adapters.
// They depend only on product-agnostic grid projection data.

import type { ReactNode } from "react";
import {
  formatGridPrice,
  gridRangePercent,
  gridStatusLabel,
  gridStatusTone,
  type GridBandPreview,
} from "../../lib/grid";

export type BotProduct = "spot" | "perpetual" | "delivery";

export const BOT_PRODUCTS: readonly BotProduct[] = ["spot", "perpetual", "delivery"];

export function botProductLabel(product: BotProduct): string {
  switch (product) {
    case "spot":
      return "Spot";
    case "perpetual":
      return "Perpetual";
    case "delivery":
      return "Delivery";
  }
}

export function botCardKicker(product: BotProduct): string {
  return product === "spot" ? "Spot Grid" : `${botProductLabel(product)} Grid`;
}

export function BotStatusPill({ status }: { status: string }) {
  const tone = gridStatusTone(status);
  return (
    <span className={`grid-pill ${tone === "good" ? "good" : tone === "warn" ? "warn" : tone === "bad" ? "bad" : ""}`}>
      <i aria-hidden="true" />
      {gridStatusLabel(status)}
    </span>
  );
}

export function BotRangeMeter({
  preview,
  reference,
  priceDecimals = 2,
  decorator,
}: {
  preview: GridBandPreview | null;
  reference: number | null;
  priceDecimals?: number;
  decorator?: ReactNode;
}) {
  const marker =
    preview && reference !== null && Number.isFinite(reference)
      ? gridRangePercent(reference, preview.lower, preview.upper)
      : null;
  return (
    <div className="grid-bot-band">
      <div className="grid-bot-band-labels">
        <span>{preview ? formatGridPrice(preview.lower, priceDecimals) : "—"}</span>
        <span>
          Ref {reference !== null && Number.isFinite(reference) ? formatGridPrice(reference, priceDecimals) : "—"}
        </span>
        <span>{preview ? formatGridPrice(preview.upper, priceDecimals) : "—"}</span>
      </div>
      <div className="grid-bot-band-track">
        {preview
          ? preview.levels.map((level, index) => (
              <span
                key={`${level}:${index}`}
                className="grid-bot-rung"
                style={{ bottom: `${gridRangePercent(level, preview.lower, preview.upper)}%` }}
              />
            ))
          : null}
        {marker !== null ? <span className="grid-bot-ref" style={{ left: `${marker}%` }} /> : null}
        {decorator}
      </div>
    </div>
  );
}

export function BotMetricGrid({
  items,
}: {
  items: { label: string; value: ReactNode; small?: string }[];
}) {
  return (
    <div className="grid-bot-metrics">
      {items.map((item, index) => (
        <div key={`${item.label}:${index}`}>
          <span>{item.label}</span>
          <strong>
            {item.value}
            {item.small ? <small> {item.small}</small> : null}
          </strong>
        </div>
      ))}
    </div>
  );
}

export function BotEmptyState({
  title,
  detail,
  icon = "⠿",
}: {
  title: string;
  detail: string;
  icon?: string;
}) {
  return (
    <div className="grid-empty">
      <span className="grid-empty-icon" aria-hidden="true">
        {icon}
      </span>
      <strong>{title}</strong>
      <span>{detail}</span>
    </div>
  );
}
