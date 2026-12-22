// Compact inverse COIN-M delivery contract strip: contract type/alias,
// lifecycle phase, expiry countdown, last-trade/settlement timestamps,
// multiplier/collateral coin and (when the mark stream is live) basis.

import { useEffect, useState } from "react";
import { useMarketFeed } from "../hooks/useMarketFeed";
import { formatAmount } from "../lib/format";
import { formatLocalDateTime } from "../lib/time";
import { formatSymbolPrice, type SymbolDisplay } from "../lib/symbolFormat";
import type { DeskState, DeskTarget } from "../lib/types";

function humanize(value: string | null | undefined): string {
  const text = (value ?? "").trim();
  if (!text) return "—";
  const spaced = text
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .replace(/[_-]+/g, " ")
    .toLowerCase();
  return spaced.charAt(0).toUpperCase() + spaced.slice(1);
}

function countdown(target: number | null | undefined, now: number): string {
  if (!target || !Number.isFinite(target)) return "—";
  const remaining = target - now;
  if (remaining <= 0) return "expired";
  const total = Math.floor(remaining / 1000);
  const days = Math.floor(total / 86400);
  const hours = Math.floor((total % 86400) / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const clock = `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  return days > 0 ? `${days}d ${clock}` : clock;
}

function phaseTone(phase: string): string {
  const normalized = phase.trim().toLowerCase();
  if (normalized === "trading" || normalized === "ready") return "good";
  if (normalized === "close_only" || normalized === "closeonly") return "warn";
  return "bad";
}

export function DeliveryInfoBar({
  target,
  display,
  state,
  debug = false,
}: {
  target: DeskTarget | null;
  display: SymbolDisplay;
  state: DeskState | null;
  debug?: boolean;
}) {
  const { markPrice, symbols, symbol } = useMarketFeed();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);

  const info = symbols.find((entry) => entry.symbol === symbol);
  const baseAsset =
    info?.base_asset ||
    target?.label?.split("/")[0]?.trim().split(/\s+/)[0] ||
    "base";
  const quoteAsset = info?.quote_asset || target?.label?.split("/")[1]?.trim().split(/\s+/)[0] || "USD";
  const contractType = target?.delivery_contract_type ?? info?.contractType ?? null;
  const alias = target?.delivery_display_alias ?? info?.displayAlias ?? null;
  const contractId = target?.delivery_contract ?? info?.contractId ?? null;
  const expiry = target?.delivery_expiry_ts ?? info?.expiryDate ?? null;
  const lastTrade =
    target?.delivery_last_trade_ts ?? info?.lastTradeTs ?? null;
  const settlement =
    target?.delivery_settlement_ts ?? info?.settlementTs ?? null;
  const multiplier = target?.delivery_multiplier ?? info?.multiplier ?? null;
  const phase = target?.phase ?? info?.phase ?? "trading";
  const tradingStatus = target?.tradingStatus ?? info?.tradingStatus ?? null;
  const mark =
    markPrice?.p ?? state?.perp?.risk?.mark?.mark ?? state?.perp?.mark?.mark ?? null;
  const index = markPrice?.i ?? null;
  const markNumber = Number(mark);
  const indexNumber = Number(index);
  const basis =
    Number.isFinite(markNumber) && markNumber > 0 && Number.isFinite(indexNumber) && indexNumber > 0
      ? markNumber - indexNumber
      : null;

  return (
    <div className="contract-strip delivery-strip" aria-label="Delivery contract info">
      <div className="contract-item">
        <span className="contract-label">Contract</span>
        <strong
          className="contract-value"
          title={contractId !== null ? `contract ${contractId}` : undefined}
        >
          {alias ?? (contractId !== null ? `#${contractId}` : "—")}
        </strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">Type</span>
        <strong className="contract-value">{humanize(contractType)}</strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">Phase</span>
        <strong className={`contract-value ${phaseTone(phase) === "good" ? "buy" : phaseTone(phase) === "bad" ? "sell" : "warn"}`}>
          {humanize(phase)}
          {tradingStatus && tradingStatus.toLowerCase() !== phase.toLowerCase()
            ? ` · ${humanize(tradingStatus)}`
            : ""}
        </strong>
      </div>
      <div className="contract-item" title={expiry ? formatLocalDateTime(expiry) : undefined}>
        <span className="contract-label">Expiry in</span>
        <strong className={`contract-value ${expiry && expiry <= now ? "sell" : ""}`}>
          {countdown(expiry, now)}
        </strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">Expiry</span>
        <strong className="contract-value">{formatLocalDateTime(expiry)}</strong>
      </div>
      <div className="contract-item contract-day-secondary">
        <span className="contract-label">Last trade</span>
        <strong className="contract-value">{formatLocalDateTime(lastTrade)}</strong>
      </div>
      <div className="contract-item contract-day-secondary">
        <span className="contract-label">Settlement</span>
        <strong className="contract-value">{formatLocalDateTime(settlement)}</strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">Multiplier</span>
        <strong className="contract-value">
          {multiplier ? `${formatAmount(multiplier)} ${quoteAsset}/contract` : "—"}
        </strong>
      </div>
      <div className="contract-item">
        <span className="contract-label">Margin asset</span>
        <strong className="contract-value">{baseAsset}</strong>
      </div>
      {mark ? (
        <div className="contract-item">
          <span className="contract-label">Mark</span>
          <strong className="contract-value">{formatSymbolPrice(mark, display)}</strong>
        </div>
      ) : null}
      {index ? (
        <div className="contract-item">
          <span className="contract-label">Basis</span>
          <strong
            className={`contract-value ${basis === null ? "" : basis >= 0 ? "buy" : "sell"}`}
            title={basis !== null ? `${formatSymbolPrice(String(index), display)} index` : undefined}
          >
            {basis !== null
              ? `${basis >= 0 ? "+" : ""}${formatSymbolPrice(String(basis), display)}`
              : "—"}
          </strong>
        </div>
      ) : null}
      {debug && target ? (
        <span className="chip neutral" title={`target ${target.id}`}>
          {target.market_data_symbol ?? target.id}
        </span>
      ) : null}
    </div>
  );
}
