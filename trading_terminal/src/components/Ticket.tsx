// Buy/sell ticket in the reference terminal's arrangement: half-tone
// Buy/Sell tabs on top, order-type row, price/amount with quick fills, an
// "Advanced" disclosure for TIF/post-only/iceberg/stop/fees, the freeze
// estimate, then the action button. Orders go through the order-system BFF;
// the engine is never called from the browser.

import { useEffect, useMemo, useState } from "react";
import { isMultipleOfStep } from "../lib/decimal";
import { getOrderStatus, newClientId } from "../lib/desk";
import { humanizeDeskError, isTargetClosedError } from "../lib/deskErrors";
import { phaseBlockedBanner, phaseBlocksTrading } from "../lib/marketPhase";
import { formatAmount } from "../lib/format";
import { displayForConfig, formatSymbolQuote } from "../lib/symbolFormat";
import { useFreezePreview } from "../hooks/useFreezePreview";
import { useMarketFeed } from "../hooks/useMarketFeed";
import type { DeskSnapshot } from "../hooks/useDesk";
import type {
  OrderType,
  PlaceBody,
  Side,
  Tif,
  TicketForm,
  VolumeUnit,
} from "../lib/types";

interface TicketSteps {
  baseLot: string;
  priceTick: string;
  baseCode: string;
}

interface Props {
  desk: DeskSnapshot;
  userId: number;
  pendingPrice: string | null;
  onConsumePrice: () => void;
}

const DEFAULT_FORM: TicketForm = {
  side: "Buy",
  type: "Limit",
  tif: "GTC",
  price: "",
  volume: "",
  volumeUnit: "base",
  postOnly: false,
  reduceOnly: false,
  iceberg: false,
  displayVolume: "",
  stopPrice: "",
  expiry: "",
  conditional: false,
  triggerPrice: "",
  triggerKind: "stop_loss",
  makerFeeRate: "",
  takerFeeRate: "",
  leverage: 10,
};

function buildPlaceBody(
  form: TicketForm,
  userId: number,
  target: string,
  withClientId: boolean,
  isPerp: boolean,
  steps: TicketSteps | null,
): { body?: PlaceBody; error?: string } {
  const volume = form.volume.trim();
  if (!volume) return { error: "Volume is required" };
  const volumeValue = Number(volume);
  if (!Number.isFinite(volumeValue) || volumeValue <= 0) {
    return { error: "Volume must be a positive number" };
  }
  const price = form.price.trim();
  if (form.type === "Limit" && !price) return { error: "Price is required for a limit order" };
  if (steps) {
    // The engine rejects an order that is not an exact tick/step multiple as
    // `invalid_order`. Reject it in the ticket instead, so the user does not
    // create a durable intent and a hold only to see it fail later. Spot quote
    // volume is sized in the quote asset, so only base volume uses `base_lot`.
    const baseVolume = isPerp || form.volumeUnit === "base";
    if (baseVolume && !isMultipleOfStep(volume, steps.baseLot)) {
      return {
        error: `Amount must be a multiple of the ${steps.baseLot} ${steps.baseCode} step`,
      };
    }
    if (form.type === "Limit" && !isMultipleOfStep(price, steps.priceTick)) {
      return { error: `Price must be a multiple of the ${steps.priceTick} tick` };
    }
  }
  const leverage = Math.floor(form.leverage);
  if (!Number.isFinite(leverage) || leverage < 1 || leverage > (isPerp ? 20 : 100)) {
    return { error: `Leverage must be between 1 and ${isPerp ? 20 : 100}` };
  }
  if (isPerp && form.stopPrice.trim()) {
    return { error: "Perp stop orders are not supported yet; use a reduce-only close" };
  }
  if (isPerp && form.iceberg) {
    return { error: "Perp iceberg orders are not supported yet" };
  }
  const body: PlaceBody = {
    side: form.side,
    user_id: userId,
    target,
    type: form.type,
    volume,
    volume_unit: form.volumeUnit,
    maker_fee_rate: form.makerFeeRate.trim() || "0",
    taker_fee_rate: form.takerFeeRate.trim() || "0",
    leverage,
  };
  if (form.tif) body.tif = form.tif;
  if (form.type === "Limit") {
    body.price = price;
    if (form.postOnly) body.post_only = true;
  }
  const stop = form.stopPrice.trim();
  if (stop) body.stop_price = stop;
  if (form.iceberg && form.type === "Limit") {
    const display = form.displayVolume.trim();
    if (display) body.display_volume = display;
  }
  if (form.tif === "GTD") {
    const expiry = Date.parse(form.expiry);
    if (!Number.isFinite(expiry)) return { error: "GTD expiry is required" };
    body.expiry_ms = expiry;
  }
  if (withClientId) body.client_order_id = newClientId();
  return { body };
}

function stateLabel(state: string): string {
  return state
    .split("_")
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(" ");
}

function percent(rate: string): string {
  const value = Number(rate);
  if (!Number.isFinite(value)) return rate;
  return `${Number((value * 100).toFixed(6))}%`;
}

function stepDecimals(step?: string): number {
  if (!step) return 0;
  const dot = step.indexOf(".");
  return dot < 0 ? 0 : step.length - dot - 1;
}

function floorToStep(value: number, step?: string): number {
  const size = Number(step);
  if (!Number.isFinite(size) || size <= 0) return value;
  // The epsilon only absorbs floating-point noise from `value / size`.
  return Math.floor(value / size + 1e-9) * size;
}

function floorToDecimals(value: number, decimals: number): number {
  const factor = 10 ** decimals;
  return Math.floor(value * factor + 1e-9) / factor;
}

function formatStep(value: number, decimals: number): string {
  return value.toFixed(decimals).replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
}

export function Ticket({ desk, userId, pendingPrice, onConsumePrice }: Props) {
  const { bbo, symbol } = useMarketFeed();
  const [form, setForm] = useState<TicketForm>(DEFAULT_FORM);

  const config = desk.state?.symbol.config ?? null;
  const display = useMemo(() => displayForConfig(config), [config]);
  const steps = useMemo<TicketSteps | null>(
    () =>
      config
        ? { baseLot: config.base_lot, priceTick: config.price_tick, baseCode: config.base_asset.code }
        : null,
    [config?.base_lot, config?.price_tick, config?.base_asset.code],
  );
  const target = symbol ?? "";
  const activeTarget = (desk.backends?.targets ?? []).find((entry) => entry.id === target);
  const isPerp = activeTarget?.product === "perpetual";
  const marketPhase = activeTarget?.phase;
  const phaseBlocksRisk = phaseBlocksTrading(marketPhase);
  const phaseBanner = phaseBlockedBanner(marketPhase, isPerp);

  // Clicking a book level fills the limit price.
  useEffect(() => {
    if (pendingPrice === null) return;
    setForm((previous) => ({ ...previous, type: previous.type === "Market" ? "Limit" : previous.type, price: pendingPrice }));
    onConsumePrice();
  }, [pendingPrice, onConsumePrice]);

  // The perp engine rejects stop/iceberg and quote-volume shapes. Clear any
  // values carried over from a spot ticket when switching markets.
  useEffect(() => {
    if (!isPerp) return;
    setForm((previous) =>
      previous.stopPrice || previous.iceberg || previous.volumeUnit !== "base"
        ? { ...previous, stopPrice: "", iceberg: false, displayVolume: "", volumeUnit: "base" }
        : previous,
    );
  }, [isPerp]);

  const update = <K extends keyof TicketForm>(key: K, value: TicketForm[K]) =>
    setForm((previous) => ({ ...previous, [key]: value }));

  const previewBody = useMemo(() => {
    if (!target || !userId || userId < 0) return null;
    const built = buildPlaceBody(form, userId, target, false, isPerp, steps);
    return built.body ?? null;
  }, [form, userId, target, isPerp, steps]);

  const preview = useFreezePreview(previewBody, Boolean(config));

  const [submitting, setSubmitting] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; title: string; text: string } | null>(null);
  const reduceOnlyException = isPerp && form.reduceOnly;
  const tradingBlocked = phaseBlocksRisk && !reduceOnlyException;
  const spotGateClosed = phaseBlocksRisk && !isPerp;

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!target) return;
    if (tradingBlocked) {
      setResult({
        ok: false,
        title: "Trading unavailable",
        text: phaseBanner ?? "This market is temporarily closed for new orders.",
      });
      return;
    }
    if (isPerp && form.conditional) {
      const volume = form.volume.trim();
      const price = form.price.trim();
      const trigger = form.triggerPrice.trim();
      if (!volume || !price || !trigger) {
        setResult({
          ok: false,
          title: "Invalid conditional",
          text: "Volume, limit price and trigger price are required",
        });
        return;
      }
      setSubmitting(true);
      try {
        const response = await desk.placeConditional({
          side: form.side,
          leverage: form.leverage,
          type: "Limit",
          tif: form.tif,
          price,
          volume,
          trigger_price: trigger,
          trigger_kind: form.triggerKind,
          reduce_only: form.reduceOnly,
          maker_fee_rate: form.makerFeeRate.trim() || "0",
          taker_fee_rate: form.takerFeeRate.trim() || "0",
          client_order_id: newClientId(),
        });
        setResult({
          ok: true,
          title: `Conditional ${response.state} · ${response.order_id}`,
          text: response.message,
        });
      } catch (error) {
        setResult({
          ok: false,
          title: "Conditional rejected",
          text: error instanceof Error ? error.message : String(error),
        });
      } finally {
        setSubmitting(false);
      }
      return;
    }
    const built = buildPlaceBody(form, userId, target, true, isPerp, steps);
    if (built.error || !built.body) {
      setResult({ ok: false, title: "Invalid ticket", text: built.error ?? "invalid ticket" });
      return;
    }
    setSubmitting(true);
    try {
      const response = await desk.place(built.body);
      const intentId = response.intent_id;
      if (intentId && (!response.sequence || response.state?.startsWith("pending"))) {
        // The perp and ledger paths return 202: the engine write is performed
        // by the dispatcher. Poll the durable intent so the ticket reports the
        // real final state instead of "accepted" with no sequence.
        let finalState = response.state ?? "pending_submit";
        let engineSequence: number | null = null;
        for (let attempt = 0; attempt < 60; attempt += 1) {
          await new Promise((resolve) => setTimeout(resolve, 250));
          try {
            const status = await getOrderStatus(target, intentId);
            finalState = status.state;
            engineSequence = status.engine_sequence;
            if (!finalState.startsWith("pending")) break;
          } catch {
            // The next attempt may see the intent after the dispatcher binds.
          }
        }
        const rejected = finalState === "rejected";
        setResult({
          ok: !rejected,
          title: `${stateLabel(finalState)} · intent ${intentId}`,
          text: rejected
            ? "the engine rejected the order; check the price tick, quantity step and post-only setting"
            : engineSequence !== null
              ? `engine sequence ${engineSequence} · ${finalState.replaceAll("_", " ")}`
              : response.message ?? finalState.replaceAll("_", " "),
        });
      } else {
        const rejected = (response.events ?? []).some((event) => event.kind === "rejected");
        const sequence = response.sequence ?? "—";
        const detail =
          response.error ??
          (response.events ?? []).find((event) => event.kind === "rejected")?.reason ??
          `${response.events?.length ?? 0} event(s) · log_index ${response.log_index ?? "—"}`;
        setResult({
          ok: !rejected && !response.error,
          title: `${rejected || response.error ? "Rejected" : "Accepted"} · sequence ${sequence}`,
          text: detail,
        });
      }
    } catch (error) {
      const message = humanizeDeskError(error);
      if (isTargetClosedError(error)) {
        void desk.refreshPhases();
        setResult({ ok: false, title: "Trading unavailable", text: message });
      } else {
        setResult({ ok: false, title: "Rejected", text: message });
      }
    } finally {
      setSubmitting(false);
    }
  };

  const market = form.type === "Market";
  const quote = config?.quote_asset.code ?? "quote";
  const base = config?.base_asset.code ?? "base";
  const effectiveUnit = isPerp ? "base" : form.volumeUnit;
  const total =
    form.price && form.volume && effectiveUnit === "base"
      ? Number(form.price) * Number(form.volume)
      : effectiveUnit === "quote" && form.volume
        ? Number(form.volume)
        : null;

  // Binance-style `Avbl`: the balance of the asset the order spends (quote for
  // a buy, base for a sell) and a `Max` button that floors to the lot/tick.
  const balances = desk.assets?.balances ?? [];
  const enforced = desk.assets?.enforced === true;
  // Perp margin is quote collateral for both a long and a short. Spot spends
  // quote on a buy and base on a sell.
  const spendAsset = isPerp ? quote : form.side === "Buy" ? quote : base;
  const spendBalance = balances.find((balance) => balance.asset === spendAsset) ?? null;
  const spendFree = Number(spendBalance?.free ?? "0");
  const referencePrice = Number(form.price || (form.side === "Buy" ? bbo.ask : bbo.bid) || 0);
  const perpAccount = isPerp ? desk.state?.perp?.account ?? null : null;
  const accountRisk = isPerp ? desk.state?.perp?.account_risk ?? null : null;
  const marginBalance =
    perpAccount !== null
      ? Number(perpAccount.available) + Number(perpAccount.held) + Number(accountRisk?.unrealized_pnl ?? 0)
      : null;
  const maintenanceMargin = accountRisk ? Number(accountRisk.maintenance_margin) : null;
  const marginRatio =
    marginBalance !== null && marginBalance > 0 && maintenanceMargin !== null
      ? (maintenanceMargin / marginBalance) * 100
      : null;
  const reducePosition = form.reduceOnly
    ? (desk.positions ?? []).find((entry) => {
        const size = Number(entry.position.size);
        return form.side === "Buy" ? size < 0 : size > 0;
      }) ?? null
    : null;
  const maxDisabled = isPerp
    ? !enforced ||
      (form.reduceOnly
        ? !reducePosition
        : !spendBalance ||
          !Number.isFinite(spendFree) ||
          spendFree <= 0 ||
          !(referencePrice > 0))
    : !enforced ||
      !spendBalance ||
      !Number.isFinite(spendFree) ||
      spendFree <= 0 ||
      !(referencePrice > 0) ||
      (form.side === "Sell" && form.volumeUnit === "quote" && !(referencePrice > 0));

  const fillMax = () => {
    if (maxDisabled) return;
    if (isPerp) {
      const raw = form.reduceOnly
        ? Math.abs(Number(reducePosition?.position.size ?? 0))
        : (spendFree * Math.max(1, Math.floor(form.leverage))) / referencePrice;
      const amount = floorToStep(raw, config?.base_lot);
      if (amount > 0) update("volume", formatStep(amount, stepDecimals(config?.base_lot)));
      return;
    }
    if (!spendBalance) return;
    if (form.volumeUnit === "base") {
      const raw = form.side === "Buy" ? spendFree / referencePrice : spendFree;
      const amount = floorToStep(raw, config?.base_lot);
      if (amount > 0) update("volume", formatStep(amount, stepDecimals(config?.base_lot)));
    } else {
      const raw = form.side === "Buy" ? spendFree : spendFree * referencePrice;
      const decimals = config?.quote_asset.decimals ?? 2;
      const amount = floorToDecimals(raw, decimals);
      if (amount > 0) update("volume", formatStep(amount, decimals));
    }
  };

  return (
    <div className="panel ticket-panel">
      <div className="ticket-account">
        <span className="muted small">user {userId}</span>
        <span className="muted small">{isPerp ? "Isolated · perpetual" : "Spot"}</span>
      </div>

      {phaseBanner ? (
        <div
          className="ticket-closed-banner"
          role="alert"
          data-market-phase={marketPhase?.trim().toLowerCase() || "closed"}
        >
          {phaseBanner}
        </div>
      ) : null}

      {isPerp && marginBalance !== null ? (
        <div className="ticket-risk" aria-label="Margin account">
          <div>
            <span className="muted small">Margin balance</span>
            <strong className="mono">
              {formatSymbolQuote(String(marginBalance), display)} {quote}
            </strong>
          </div>
          <div>
            <span className="muted small">Maint. margin</span>
            <strong className="mono" title={maintenanceMargin !== null ? formatSymbolQuote(String(maintenanceMargin), display) : undefined}>
              {maintenanceMargin !== null ? formatSymbolQuote(String(maintenanceMargin), display) : "—"}
            </strong>
          </div>
          <div>
            <span className="muted small">Margin ratio</span>
            <strong className={`mono ${marginRatio !== null && marginRatio >= 80 ? "sell" : marginRatio !== null && marginRatio >= 50 ? "warn" : ""}`}>
              {marginRatio !== null ? `${marginRatio.toFixed(2)}%` : "—"}
            </strong>
          </div>
        </div>
      ) : null}

      <div className="side-tabs">
        <button
          type="button"
          className={`side-tab buy ${form.side === "Buy" ? "active" : ""}`}
          disabled={spotGateClosed}
          onClick={() => update("side", "Buy" as Side)}
        >
          Buy{isPerp ? " / Long" : ""}
        </button>
        <button
          type="button"
          className={`side-tab sell ${form.side === "Sell" ? "active" : ""}`}
          disabled={spotGateClosed}
          onClick={() => update("side", "Sell" as Side)}
        >
          Sell{isPerp ? " / Short" : ""}
        </button>
      </div>

      <form onSubmit={submit} className="ticket-form">
        <fieldset className="ticket-fieldset" disabled={spotGateClosed}>
        <div className="type-row">
          <select
            value={form.type}
            disabled={isPerp && form.conditional}
            onChange={(event) => update("type", event.target.value as OrderType)}
          >
            <option value="Limit">Limit</option>
            <option value="Market">Market</option>
          </select>
          <span className="type-hint">{isPerp ? `${form.leverage}x` : "Spot"}</span>
        </div>

        {isPerp ? (
          <label className="check">
            <input
              type="checkbox"
              checked={form.conditional}
              onChange={(event) => {
                const conditional = event.target.checked;
                setForm((previous) => ({
                  ...previous,
                  conditional,
                  type: conditional ? "Limit" : previous.type,
                }));
              }}
            />
            Conditional (mark trigger)
          </label>
        ) : null}

        {isPerp && form.conditional ? (
          <>
            <label className="line-field">
              <span className="line-label">Trigger price</span>
              <input
                value={form.triggerPrice}
                inputMode="decimal"
                onChange={(event) => update("triggerPrice", event.target.value)}
              />
              <span className="line-unit">{quote}</span>
            </label>
            <label className="line-field">
              <span className="line-label">Trigger</span>
              <select
                value={form.triggerKind}
                onChange={(event) =>
                  update("triggerKind", event.target.value as TicketForm["triggerKind"])
                }
              >
                <option value="stop_loss">Stop loss</option>
                <option value="take_profit">Take profit</option>
              </select>
              <span className="line-unit" />
            </label>
            <div className="muted small">
              {form.triggerPrice
                ? `Submits the ${form.type.toLowerCase()} order when mark ${
                    (form.side === "Buy") === (form.triggerKind === "stop_loss") ? "≥" : "≤"
                  } ${form.triggerPrice}.`
                : "The mark trigger worker submits the limit order when the condition crosses."}
            </div>
          </>
        ) : null}

        {isPerp ? (
          <label className="line-field">
            <span className="line-label">Leverage</span>
            <input
              type="number"
              min={1}
              max={20}
              step={1}
              value={form.leverage}
              onChange={(event) => {
                const next = Number(event.target.value);
                update("leverage", Number.isFinite(next) ? Math.min(20, Math.max(1, Math.floor(next))) : 1);
              }}
            />
            <span className="line-unit">x</span>
          </label>
        ) : null}

        {isPerp ? (
          <label className="check">
            <input
              type="checkbox"
              checked={form.reduceOnly}
              onChange={(event) => update("reduceOnly", event.target.checked)}
            />
            Reduce-only (close or reduce; no new initial margin)
          </label>
        ) : null}

        {market ? (
          <div className="market-note muted small">
            Executes immediately against the book; the unfilled remainder is cancelled.
          </div>
        ) : (
          <label className="line-field">
            <span className="line-label">Price</span>
            <input
              value={form.price}
              placeholder={config?.price_tick ?? ""}
              inputMode="decimal"
              onChange={(event) => update("price", event.target.value)}
            />
            <span className="line-unit">{quote}</span>
          </label>
        )}
        {!market ? (
          <div className="quick-buttons">
            <button type="button" disabled={!bbo.bid} onClick={() => update("price", bbo.bid ?? "")}>Bid</button>
            <button type="button" disabled={!bbo.ask} onClick={() => update("price", bbo.ask ?? "")}>Ask</button>
            <button
              type="button"
              disabled={!bbo.bid || !bbo.ask}
              onClick={() => update("price", String((Number(bbo.bid) + Number(bbo.ask)) / 2))}
            >
              Mid
            </button>
          </div>
        ) : null}

        <label className="line-field">
          <span className="line-label">Amount</span>
          <input
            value={form.volume}
            placeholder={config?.base_lot ?? ""}
            inputMode="decimal"
            onChange={(event) => update("volume", event.target.value)}
          />
          <span className="line-unit">
            <select
              value={isPerp ? "base" : form.volumeUnit}
              disabled={isPerp}
              onChange={(event) => update("volumeUnit", event.target.value as VolumeUnit)}
            >
              <option value="base">{base}</option>
              <option value="quote">{quote}</option>
            </select>
          </span>
        </label>
        <div className="balance-row">
          <span className="muted small">
            Avbl{" "}
            <span className="mono">
              {!desk.assets
                ? "—"
                : enforced && spendBalance
                  ? `${formatAmount(spendBalance.free)} ${spendAsset}`
                  : "—"}
            </span>
          </span>
          {enforced ? (
            <button type="button" className="max-button" onClick={fillMax} disabled={maxDisabled}>
              Max
            </button>
          ) : (
            <span className="muted small">{desk.assets ? "balances unavailable" : ""}</span>
          )}
        </div>
        {total !== null && Number.isFinite(total) ? (
          <div className="total-row">
            <span className="muted small">{isPerp ? "Cost" : "Total"}</span>
            <span className="num">{formatSymbolQuote(String(total), display)} {quote}</span>
          </div>
        ) : null}

        {isPerp && preview.perpetual ? (
          <div className="perp-terms">
            <div>
              <span>{form.reduceOnly ? "Reduce-only" : "Position"}</span>
              <strong>
                {form.reduceOnly
                  ? "yes"
                  : preview.perpetual.position.charAt(0).toUpperCase() + preview.perpetual.position.slice(1)}
              </strong>
            </div>
            {!form.reduceOnly ? (
              <>
                <div>
                  <span>Initial margin</span>
                  <strong>{formatAmount(preview.perpetual.initial_margin)} {preview.perpetual.fee.asset}</strong>
                </div>
                <div>
                  <span>Notional</span>
                  <strong>{formatAmount(preview.perpetual.notional)} {preview.perpetual.fee.asset}</strong>
                </div>
              </>
            ) : null}
            <div>
              <span>Fee</span>
              <strong>{formatAmount(preview.perpetual.fee.amount)} {preview.perpetual.fee.asset}</strong>
            </div>
          </div>
        ) : null}

        <details className="advanced">
          <summary className="muted small">{isPerp ? "Advanced — TIF, post-only, fees" : "Advanced — TIF, post-only, iceberg, stop, fees"}</summary>
          <div className="advanced-body">
            <label className="line-field">
              <span className="line-label">TIF</span>
              <select value={form.tif} onChange={(event) => update("tif", event.target.value as Tif)}>
                <option value="GTC">GTC</option>
                <option value="IOC">IOC</option>
                <option value="FOK">FOK</option>
                <option value="GTD">GTD</option>
              </select>
              <span className="line-unit" />
            </label>
            {form.tif === "GTD" ? (
              <label className="line-field">
                <span className="line-label">GTD expiry</span>
                <input type="datetime-local" value={form.expiry} onChange={(event) => update("expiry", event.target.value)} />
                <span className="line-unit" />
              </label>
            ) : null}
            {form.type === "Limit" ? (
              <>
                <label className="check">
                  <input type="checkbox" checked={form.postOnly} onChange={(event) => update("postOnly", event.target.checked)} />
                  Post-only (maker only, refuses to cross)
                </label>
                {!isPerp ? (
                  <>
                    <label className="check">
                      <input type="checkbox" checked={form.iceberg} onChange={(event) => update("iceberg", event.target.checked)} />
                      Iceberg (show only the display tranche)
                    </label>
                    {form.iceberg ? (
                      <label className="line-field">
                        <span className="line-label">Display tranche</span>
                        <input value={form.displayVolume} inputMode="decimal" onChange={(event) => update("displayVolume", event.target.value)} />
                        <span className="line-unit">{base}</span>
                      </label>
                    ) : null}
                  </>
                ) : null}
              </>
            ) : null}
            {!isPerp ? (
              <label className="line-field">
                <span className="line-label">Stop trigger</span>
                <input
                  value={form.stopPrice}
                  inputMode="decimal"
                  placeholder="0 = not a stop"
                  onChange={(event) => update("stopPrice", event.target.value)}
                />
                <span className="line-unit">{quote}</span>
              </label>
            ) : null}
            <div className="fee-grid">
              <label className="line-field">
                <span className="line-label">Maker fee</span>
                <input value={form.makerFeeRate} placeholder="0" inputMode="decimal" onChange={(event) => update("makerFeeRate", event.target.value)} />
                <span className="line-unit" />
              </label>
              <label className="line-field">
                <span className="line-label">Taker fee</span>
                <input value={form.takerFeeRate} placeholder="0" inputMode="decimal" onChange={(event) => update("takerFeeRate", event.target.value)} />
                <span className="line-unit" />
              </label>
            </div>
          </div>
        </details>

        <div className="freeze-preview">
          <div className="freeze-row">
            <span className="muted small">
              {isPerp ? (form.reduceOnly ? "Estimated fee" : "Estimated margin + fee") : "Estimated freeze"}
            </span>
            <span className="freeze-value mono">
              {form.reduceOnly && preview.perpetual
                ? `${preview.perpetual.fee.amount} ${preview.perpetual.fee.asset}`
                : preview.freeze
                  ? `${preview.freeze.amount} ${preview.freeze.asset}`
                  : "—"}
            </span>
          </div>
          <div className="muted small">
            {preview.error ??
              (preview.freeze
                ? `${preview.maker ? "worst-case maker" : "taker"} · ${preview.freeze.basis} · fee ${percent(preview.freeze.fee_rate)} · ref ${preview.freeze.reference_price}`
                : "Fill the ticket to preview the order-system freeze.")}
          </div>
          <div className="muted small">{isPerp ? "isolated margin" : "demo estimate · engine holds no balances"}</div>
        </div>

        <button type="submit" className={`submit ${form.side === "Buy" ? "buy" : "sell"}`} disabled={submitting || tradingBlocked}>
          {submitting ? "Submitting…" : `${form.side === "Buy" ? "Buy" : "Sell"} ${base}${isPerp ? ` · ${form.leverage}x` : ""}`}
        </button>
        </fieldset>
      </form>

      {result ? (
        <div className={`result-banner ${result.ok ? "good" : "bad"}`}>
          <strong>{result.title}</strong>
          <span>{result.text}</span>
        </div>
      ) : null}
    </div>
  );
}
