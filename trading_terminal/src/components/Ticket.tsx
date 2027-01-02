// Buy/sell ticket in the reference terminal's arrangement: half-tone
// Buy/Sell tabs on top, order-type row, price/amount with quick fills, an
// "Advanced" disclosure for TIF/post-only/iceberg/stop/fees, the freeze
// estimate, then the action button. Orders go through the order-system BFF;
// the engine is never called from the browser.

import { useEffect, useMemo, useRef, useState } from "react";
import { isMultipleOfStep, midSnappedToTick } from "../lib/decimal";
import { getOrderStatus, newClientId } from "../lib/desk";
import { humanizeDeskError, isTargetClosedError } from "../lib/deskErrors";
import { PENDING_REJECTED_COPY, rejectedOrderCopy } from "../lib/orderReasons";
import { cancelReasonText } from "../lib/notifications";
import { perpPriceBandError } from "../lib/orderValidation";
import { targetForFeedSymbol } from "../lib/catalog";
import { deskSessionKey } from "../lib/session";
import { effectiveMarketPhase, phaseBlockedBanner, phaseBlocksTrading } from "../lib/marketPhase";
import { formatAmount, formatAmountCompact } from "../lib/format";
import {
  displayForConfig,
  formatSymbolPrice,
  formatSymbolQuote,
} from "../lib/symbolFormat";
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
  debug?: boolean;
}

interface TicketConfirmation {
  kind: "order" | "conditional";
  lines: Array<[string, string]>;
  body?: PlaceBody;
  conditional?: {
    side: Side;
    leverage: number;
    type: "Limit" | "Market";
    tif: Tif;
    price: string;
    volume: string;
    trigger_price: string;
    trigger_kind: "take_profit" | "stop_loss";
    reduce_only: boolean;
    maker_fee_rate: string;
    taker_fee_rate: string;
    client_order_id: string;
  };
  side: Side;
  symbol: string;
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
    return { error: "Stop orders are not supported on derivative tickets yet; use a reduce-only close" };
  }
  if (isPerp && form.iceberg) {
    return { error: "Iceberg orders are not supported on derivative tickets yet" };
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

/** Plain decimal (never exponent notation) for local inverse estimates. */
function plainNumber(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "0";
  return value.toFixed(8).replace(/(\.\d*?)0+$/, "$1").replace(/\.$/, "");
}

export function Ticket({ desk, userId, pendingPrice, onConsumePrice, debug = false }: Props) {
  const { bbo, markPrice, symbol } = useMarketFeed();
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
  const activeTarget = targetForFeedSymbol(desk.backends?.targets ?? [], target);
  const isPerp = activeTarget?.product === "perpetual";
  const isDelivery = activeTarget?.product === "delivery";
  const isDerivative = isPerp || isDelivery;
  const multiplier = Number(activeTarget?.delivery_multiplier ?? 0);
  const marketPhase = effectiveMarketPhase(activeTarget?.phase, activeTarget?.tradingStatus);
  const phaseBlocksRisk = phaseBlocksTrading(marketPhase);
  const phaseBanner = phaseBlockedBanner(marketPhase, isDerivative, activeTarget?.marketHours);
  const sessionKey = `${deskSessionKey(target, userId)}:${isDelivery ? "delivery" : isPerp ? "perp" : "spot"}`;
  const sessionRef = useRef(sessionKey);

  const [submitting, setSubmitting] = useState(false);
  const [result, setResult] = useState<{
    ok: boolean;
    title: string;
    text: string;
    sequence?: number | null;
    intentId?: string | null;
    clientOrderId?: string | null;
  } | null>(null);
  const [confirmation, setConfirmation] = useState<TicketConfirmation | null>(null);

  // Reset the form and result when product/target/user changes; a spot ticket
  // value or old error must never carry into a leveraged or different market.
  useEffect(() => {
    if (sessionRef.current === sessionKey) return;
    sessionRef.current = sessionKey;
    setForm(DEFAULT_FORM);
    setResult(null);
    setConfirmation(null);
    setSubmitting(false);
  }, [sessionKey]);

  // Escape dismisses an open confirmation summary so the trader can edit.
  useEffect(() => {
    if (confirmation === null) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setConfirmation(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [confirmation]);

  // Clicking a book level fills the limit price.
  useEffect(() => {
    if (pendingPrice === null) return;
    setForm((previous) => ({ ...previous, type: previous.type === "Market" ? "Limit" : previous.type, price: pendingPrice }));
    setConfirmation(null);
    onConsumePrice();
  }, [pendingPrice, onConsumePrice]);

  // The derivative engine rejects stop/iceberg and quote-volume shapes. Clear
  // any values carried over from a spot ticket when switching markets.
  useEffect(() => {
    if (!isDerivative) return;
    setForm((previous) =>
      previous.stopPrice || previous.iceberg || previous.volumeUnit !== "base"
        ? { ...previous, stopPrice: "", iceberg: false, displayVolume: "", volumeUnit: "base" }
        : previous,
    );
  }, [isDerivative]);

  const update = <K extends keyof TicketForm>(key: K, value: TicketForm[K]) => {
    setConfirmation(null);
    setForm((previous) => ({ ...previous, [key]: value }));
  };

  useEffect(() => {
    const onSide = (event: Event) => {
      const side = (event as CustomEvent<string>).detail;
      if (side === "Buy" || side === "Sell") {
        setConfirmation(null);
        setForm((previous) => ({ ...previous, side }));
      }
    };
    window.addEventListener("terminal:side", onSide);
    return () => window.removeEventListener("terminal:side", onSide);
  }, []);

  // Keep the result banner live from private stream events even after the
  // initial intent poll finished (for example a resting order later cancelled).
  useEffect(() => {
    const report = desk.lastOrderReport;
    if (!report) return;
    setResult((current) => {
      if (!current) return current;
      const matches =
        (current.sequence !== undefined &&
          current.sequence !== null &&
          Number(report.i) === current.sequence) ||
        (current.clientOrderId !== undefined &&
          current.clientOrderId !== null &&
          report.c === current.clientOrderId);
      if (!matches) return current;
      const side = report.S === "BUY" ? "Buy" : "Sell";
      if (report.k === "triggered") {
        return {
          ...current,
          ok: true,
          title: "Triggered",
          text: `${side} ${report.q} @ ${report.p} · seq ${report.i}`,
        };
      }
      if (report.x === "TRADE" || report.X === "FILLED" || report.X === "PARTIALLY_FILLED") {
        const filled = report.X === "FILLED";
        return {
          ...current,
          ok: true,
          title: filled ? "Filled" : "Partially filled",
          text: `${side} ${report.z || report.l} @ ${report.L || report.p} · seq ${report.i}`,
        };
      }
      if (report.x === "CANCELED" || report.x === "CANCELLED" || report.X === "CANCELED") {
        return {
          ...current,
          ok: false,
          title: "Cancelled",
          text: `seq ${report.i} · ${cancelReasonText(report.r)}`,
        };
      }
      if (report.x === "REJECTED" || report.X === "REJECTED") {
        return { ...current, ok: false, title: "Rejected", text: report.r?.replaceAll("_", " ") ?? current.text };
      }
      if (report.x === "EXPIRED" || report.X === "EXPIRED") {
        return { ...current, ok: false, title: "Expired", text: `seq ${report.i}` };
      }
      return current;
    });
  }, [desk.lastOrderReport]);

  const previewBody = useMemo(() => {
    if (!target || !userId || userId < 0) return null;
    const built = buildPlaceBody(form, userId, target, false, isDerivative, steps);
    return built.body ?? null;
  }, [form, userId, target, isDerivative, steps]);

  const preview = useFreezePreview(previewBody, Boolean(config));

  const reduceOnlyException = isDerivative && form.reduceOnly;
  const tradingBlocked = phaseBlocksRisk && !reduceOnlyException;
  const spotGateClosed = phaseBlocksRisk && !isDerivative;

  const symbolLabel =
    config
      ? `${config.base_asset.code}/${config.quote_asset.code}${
          isDelivery && activeTarget?.delivery_display_alias
            ? ` ${activeTarget.delivery_display_alias}`
            : ""
        }`
      : target.toUpperCase();

  const prepare = (event: React.FormEvent) => {
    event.preventDefault();
    if (!target) return;
    setResult(null);
    setConfirmation(null);
    if (tradingBlocked) {
      setResult({
        ok: false,
        title: "Trading unavailable",
        text: phaseBanner ?? "This market is temporarily closed for new orders.",
      });
      return;
    }
    if (isDerivative && form.conditional) {
      const volume = form.volume.trim();
      const price = form.price.trim();
      const trigger = form.triggerPrice.trim();
      const marketConditional = form.type === "Market";
      if (!volume || !trigger || (!marketConditional && !price)) {
        setResult({
          ok: false,
          title: "Invalid conditional",
          text: marketConditional
            ? "Volume and trigger price are required"
            : "Volume, limit price and trigger price are required",
        });
        return;
      }
      if (!/^\d+(?:\.\d+)?$/.test(trigger) || !(Number(trigger) > 0)) {
        setResult({
          ok: false,
          title: "Invalid conditional",
          text: "Enter a positive trigger price",
        });
        return;
      }
      if (steps && !isMultipleOfStep(volume, steps.baseLot)) {
        setResult({
          ok: false,
          title: "Invalid conditional",
          text: `Amount must be a multiple of the ${steps.baseLot} ${steps.baseCode} step`,
        });
        return;
      }
      if (steps && !isMultipleOfStep(trigger, steps.priceTick)) {
        setResult({
          ok: false,
          title: "Invalid conditional",
          text: `Trigger price must be a multiple of the ${steps.priceTick} tick`,
        });
        return;
      }
      const mark =
        desk.state?.perp?.risk?.mark?.mark ??
        desk.state?.perp?.mark?.mark ??
        markPrice?.p ??
        null;
      const markPositive = mark !== null && Number(mark) > 0;
      if (marketConditional && !markPositive) {
        setResult({
          ok: false,
          title: "Invalid conditional",
          text: "A live mark is required to size a market-at-trigger order",
        });
        return;
      }
      if (!marketConditional) {
        if (steps && !isMultipleOfStep(price, steps.priceTick)) {
          setResult({
            ok: false,
            title: "Invalid conditional",
            text: `Limit price must be a multiple of the ${steps.priceTick} tick`,
          });
          return;
        }
        const bandError = perpPriceBandError(price, mark, 500, config?.price_tick);
        if (bandError) {
          setResult({ ok: false, title: "Invalid conditional", text: bandError });
          return;
        }
      }
      const referencePrice = marketConditional ? String(mark) : price;
      const conditional = {
        side: form.side,
        leverage: form.leverage,
        type: (marketConditional ? "Market" : "Limit") as "Limit" | "Market",
        tif: (marketConditional ? "IOC" : form.tif) as Tif,
        price: referencePrice,
        volume,
        trigger_price: trigger,
        trigger_kind: form.triggerKind,
        reduce_only: form.reduceOnly,
        maker_fee_rate: form.makerFeeRate.trim() || "0",
        taker_fee_rate: form.takerFeeRate.trim() || "0",
        client_order_id: newClientId(),
      };
      const cross =
        (form.side === "Buy") === (form.triggerKind === "stop_loss") ? "≥" : "≤";
      const conditionalBaseNotional =
        isDelivery &&
        multiplier > 0 &&
        Number(referencePrice) > 0 &&
        Number(volume) > 0
          ? (Number(volume) * multiplier) / Number(referencePrice)
          : null;
      const conditionalNotional = isDelivery
        ? conditionalBaseNotional
        : Number(referencePrice) * Number(volume);
      const conditionalMargin =
        conditionalBaseNotional !== null
          ? conditionalBaseNotional / Math.max(1, Math.floor(form.leverage))
          : null;
      const conditionalLines: Array<[string, string]> = [
        ["Side", form.side],
        ["Symbol", symbolLabel],
        ["Conditional", form.triggerKind === "take_profit" ? "Take profit" : "Stop loss"],
        ["Execution", marketConditional ? `Market at mark ${cross} trigger` : "Limit at trigger"],
        ["Trigger (mark)", `${formatSymbolPrice(trigger, display)} ${quote}`],
        [
          marketConditional ? "Reference (mark)" : "Limit price",
          `${formatSymbolPrice(referencePrice, display)} ${quote}`,
        ],
        ["Amount", `${formatAmount(volume)} ${isDelivery ? "contracts" : base}`],
      ];
      if (conditionalNotional !== null && Number.isFinite(conditionalNotional) && conditionalNotional > 0) {
        conditionalLines.push([
          "Notional",
          isDelivery
            ? `${formatAmount(plainNumber(conditionalNotional))} ${base}`
            : `${formatSymbolQuote(String(conditionalNotional), display)} ${quote}`,
        ]);
      }
      if (conditionalMargin !== null) {
        conditionalLines.push([
          "Est. initial margin",
          `${formatAmount(plainNumber(conditionalMargin))} ${base}`,
        ]);
      }
      conditionalLines.push(["Leverage", `${form.leverage}x`]);
      conditionalLines.push(["Reduce-only", form.reduceOnly ? "Yes" : "No"]);
      setConfirmation({
        kind: "conditional",
        conditional,
        side: form.side,
        symbol: symbolLabel,
        lines: conditionalLines,
      });
      return;
    }
    const built = buildPlaceBody(form, userId, target, true, isDerivative, steps);
    if (built.error || !built.body) {
      setResult({ ok: false, title: "Invalid ticket", text: built.error ?? "invalid ticket" });
      return;
    }
    if (isDerivative && form.type === "Limit") {
      const mark =
        desk.state?.perp?.risk?.mark?.mark ??
        desk.state?.perp?.mark?.mark ??
        markPrice?.p ??
        null;
      const bandError = perpPriceBandError(
        built.body.price ?? "",
        mark,
        500,
        config?.price_tick,
      );
      if (bandError) {
        setResult({ ok: false, title: "Invalid ticket", text: bandError });
        return;
      }
    }
    const lines: Array<[string, string]> = [
      ["Side", form.side],
      ["Symbol", symbolLabel],
      ["Type", `${form.type}${form.type === "Limit" ? ` · ${form.tif}` : ""}`],
      [
        "Price",
        form.type === "Market" ? "Market" : `${formatSymbolPrice(form.price, display)} ${quote}`,
      ],
      [
        "Amount",
        `${formatAmount(form.volume)} ${
          isDelivery ? "contracts" : effectiveUnit === "quote" ? quote : base
        }`,
      ],
    ];
    if (isDelivery) {
      if (preview.delivery) {
        const terms = preview.delivery;
        lines.push([
          "Notional",
          `${formatAmount(terms.notional_base)} ${terms.fee.asset}`,
        ]);
        if (!form.reduceOnly) {
          lines.push([
            "Est. initial margin",
            `${formatAmount(terms.initial_margin)} ${terms.fee.asset}`,
          ]);
        }
      } else {
        const reference = Number(form.price || (form.side === "Buy" ? bbo.ask : bbo.bid) || 0);
        if (multiplier > 0 && reference > 0 && Number(form.volume) > 0) {
          const baseNotional = (Number(form.volume) * multiplier) / reference;
          lines.push(["Est. notional", `${formatAmount(plainNumber(baseNotional))} ${base}`]);
          lines.push([
            "Est. initial margin",
            `${formatAmount(
              plainNumber(baseNotional / Math.max(1, Math.floor(form.leverage))),
            )} ${base}`,
          ]);
        }
      }
    } else if (total !== null && Number.isFinite(total)) {
      lines.push(["Notional", `${formatSymbolQuote(String(total), display)} ${quote}`]);
    }
    if (isDerivative) {
      lines.push(["Leverage", `${form.leverage}x`]);
      lines.push(["Reduce-only", form.reduceOnly ? "Yes" : "No"]);
    }
    if (preview.freeze) {
      lines.push([
        isDerivative ? (form.reduceOnly ? "Est. fee" : "Est. margin + fee") : "Est. freeze",
        `${formatAmount(form.reduceOnly && preview.perpetual ? preview.perpetual.fee.amount : preview.freeze.amount)} ${
          form.reduceOnly && preview.perpetual
            ? preview.perpetual.fee.asset
            : preview.freeze.asset
        }`,
      ]);
    }
    setConfirmation({
      kind: "order",
      body: built.body,
      side: form.side,
      symbol: symbolLabel,
      lines,
    });
  };

  const executeConfirmation = async () => {
    if (!confirmation || !target) return;
    setSubmitting(true);
    setResult(null);
    try {
      if (confirmation.kind === "conditional" && confirmation.conditional) {
        const response = await desk.placeConditional(confirmation.conditional);
        setConfirmation(null);
        setResult({
          ok: true,
          title: `Conditional ${response.state} · ${response.order_id}`,
          text: response.message,
          clientOrderId: confirmation.conditional.client_order_id,
        });
        return;
      }
      if (!confirmation.body) return;
      const response = await desk.place(confirmation.body);
      setConfirmation(null);
      const intentId = response.intent_id;
      if (intentId && (!response.sequence || response.state?.startsWith("pending"))) {
        let finalState = response.state ?? "pending_submit";
        let engineSequence: number | null = null;
        for (let attempt = 0; attempt < 80; attempt += 1) {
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
            ? PENDING_REJECTED_COPY
            : engineSequence !== null
              ? `engine sequence ${engineSequence} · ${finalState.replaceAll("_", " ")}`
              : response.message ?? finalState.replaceAll("_", " "),
          sequence: engineSequence,
          intentId,
          clientOrderId: confirmation.body.client_order_id ?? null,
        });
      } else {
        const rejectedEvent = (response.events ?? []).find(
          (event) => event.kind === "rejected",
        );
        const rejected = Boolean(rejectedEvent);
        const sequence = response.sequence ?? null;
        const detail = rejectedEvent
          ? rejectedOrderCopy(rejectedEvent.reason)
          : response.error
            ? humanizeDeskError(response.error)
            : `${response.events?.length ?? 0} event(s) · log_index ${response.log_index ?? "—"}`;
        setResult({
          ok: !rejected && !response.error,
          title: `${rejected || response.error ? "Rejected" : "Accepted"} · sequence ${sequence ?? "—"}`,
          text: detail,
          sequence,
          intentId: response.intent_id ?? null,
          clientOrderId: confirmation.body.client_order_id ?? null,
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
  const effectiveUnit = isDerivative ? "base" : form.volumeUnit;
  const total = isDelivery
    ? null
    : form.price && form.volume && effectiveUnit === "base"
      ? Number(form.price) * Number(form.volume)
      : effectiveUnit === "quote" && form.volume
        ? Number(form.volume)
        : null;

  // Binance-style `Avbl`: the balance of the asset the order spends. Perp
  // margin is quote collateral; inverse delivery collateral is the base coin.
  const balances = desk.assets?.balances ?? [];
  const enforced = desk.assets?.enforced === true;
  const spendAsset = isDelivery ? base : isPerp ? quote : form.side === "Buy" ? quote : base;
  const spendBalance = balances.find((balance) => balance.asset === spendAsset) ?? null;
  const spendFree = Number(spendBalance?.free ?? "0");
  const referencePrice = Number(form.price || (form.side === "Buy" ? bbo.ask : bbo.bid) || 0);
  const perpAccount = isDerivative ? desk.state?.perp?.account ?? null : null;
  const accountRisk = isDerivative ? desk.state?.perp?.account_risk ?? null : null;
  const marginBalance =
    perpAccount !== null
      ? Number(perpAccount.available) + Number(perpAccount.held) + Number(accountRisk?.unrealized_pnl ?? 0)
      : null;
  const maintenanceMargin = accountRisk ? Number(accountRisk.maintenance_margin) : null;
  const marginRatio =
    marginBalance !== null && marginBalance > 0 && maintenanceMargin !== null
      ? (maintenanceMargin / marginBalance) * 100
      : null;
  const marginFormat = (value: number): string =>
    isDelivery
      ? `${formatAmount(String(value))} ${base}`
      : `${formatSymbolQuote(String(value), display)} ${quote}`;
  const reducePosition = form.reduceOnly
    ? (desk.positions ?? []).find((entry) => {
        const size = Number(entry.position.size);
        return form.side === "Buy" ? size < 0 : size > 0;
      }) ?? null
    : null;
  const maxDisabled = isDerivative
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

  const fillFraction = (fraction: number) => {
    if (maxDisabled || fraction <= 0) return;
    if (isDerivative) {
      const raw = form.reduceOnly
        ? Math.abs(Number(reducePosition?.position.size ?? 0)) * fraction
        : isDelivery
          ? multiplier > 0 && referencePrice > 0
            ? (spendFree * referencePrice * Math.max(1, Math.floor(form.leverage)) * fraction) /
              multiplier
            : spendFree * Math.max(1, Math.floor(form.leverage)) * fraction
          : (spendFree * Math.max(1, Math.floor(form.leverage)) * fraction) / referencePrice;
      const amount = floorToStep(raw, config?.base_lot);
      if (amount > 0) update("volume", formatStep(amount, stepDecimals(config?.base_lot)));
      return;
    }
    if (!spendBalance) return;
    if (form.volumeUnit === "base") {
      const raw = (form.side === "Buy" ? spendFree / referencePrice : spendFree) * fraction;
      const amount = floorToStep(raw, config?.base_lot);
      if (amount > 0) update("volume", formatStep(amount, stepDecimals(config?.base_lot)));
    } else {
      const raw = (form.side === "Buy" ? spendFree : spendFree * referencePrice) * fraction;
      const decimals = config?.quote_asset.decimals ?? 2;
      const amount = floorToDecimals(raw, decimals);
      if (amount > 0) update("volume", formatStep(amount, decimals));
    }
  };
  const fillMax = () => fillFraction(1);
  const deliveryTerms = isDelivery ? preview.delivery : null;
  const estimateFee = deliveryTerms?.fee ?? preview.perpetual?.fee ?? null;
  const deliveryBaseNotional =
    deliveryTerms?.notional_base ??
    (isDelivery && multiplier > 0 && referencePrice > 0 && Number(form.volume) > 0
      ? plainNumber((Number(form.volume) * multiplier) / referencePrice)
      : null);
  const deliveryInitialMargin =
    deliveryTerms?.initial_margin ??
    (deliveryBaseNotional !== null
      ? plainNumber(Number(deliveryBaseNotional) / Math.max(1, Math.floor(form.leverage)))
      : null);
  const deliveryAsset = deliveryTerms?.fee.asset ?? base;

  return (
    <div className="panel ticket-panel">
      <div className="ticket-account">
        <span className="muted small">user {userId}</span>
        <span className="muted small">
          {isDelivery
            ? "Inverse · delivery"
            : isPerp
              ? "Isolated · perpetual"
              : "Spot"}
        </span>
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

      {isDerivative && marginBalance !== null ? (
        <div className="ticket-risk" aria-label="Margin account">
          <div>
            <span className="muted small">
              {isDelivery ? `${base} collateral` : "Margin balance"}
            </span>
            <strong className="mono">{marginFormat(marginBalance)}</strong>
          </div>
          <div>
            <span className="muted small">Maint. margin</span>
            <strong
              className="mono"
              title={
                maintenanceMargin !== null
                  ? marginFormat(maintenanceMargin)
                  : undefined
              }
            >
              {maintenanceMargin !== null ? marginFormat(maintenanceMargin) : "—"}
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
          Buy{isDerivative ? " / Long" : ""}
        </button>
        <button
          type="button"
          className={`side-tab sell ${form.side === "Sell" ? "active" : ""}`}
          disabled={spotGateClosed}
          onClick={() => update("side", "Sell" as Side)}
        >
          Sell{isDerivative ? " / Short" : ""}
        </button>
      </div>

      <form onSubmit={prepare} className="ticket-form">
        <fieldset className="ticket-fieldset" disabled={spotGateClosed}>
        <div className="type-row">
          <select
            value={form.type}
            aria-label="Order type"
            onChange={(event) => update("type", event.target.value as OrderType)}
          >
            <option value="Limit">Limit</option>
            <option value="Market">{isDerivative && form.conditional ? "Market at trigger" : "Market"}</option>
          </select>
          <span className="type-hint">{isDerivative ? `${form.leverage}x` : "Spot"}</span>
        </div>

        {isDerivative ? (
          <label className="check">
            <input
              type="checkbox"
              checked={form.conditional}
              onChange={(event) => update("conditional", event.target.checked)}
            />
            Conditional (mark trigger)
          </label>
        ) : null}

        {isDerivative && form.conditional ? (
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
                ? `Submits a ${form.type === "Market" ? "market" : "limit"} order when mark ${
                    (form.side === "Buy") === (form.triggerKind === "stop_loss") ? "≥" : "≤"
                  } ${form.triggerPrice}.`
                : "The mark trigger worker submits the order when the condition crosses."}
            </div>
            <div className="muted small">
              Mark-price triggers only; last-price stops are not yet supported by the ledger conditional path.
            </div>
          </>
        ) : null}

        {isDerivative ? (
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

        {isDerivative ? (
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
            {isDerivative && form.conditional
              ? "Executes at market when the mark trigger crosses; the live mark sizes the margin hold."
              : "Executes immediately against the book; the unfilled remainder is cancelled."}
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
              onClick={() => update("price", midSnappedToTick(bbo.bid ?? "0", bbo.ask ?? "0", config?.price_tick))}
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
              value={isDerivative ? "base" : form.volumeUnit}
              disabled={isDerivative}
              onChange={(event) => update("volumeUnit", event.target.value as VolumeUnit)}
            >
              <option value="base">{isDelivery ? "contracts" : base}</option>
              <option value="quote">{quote}</option>
            </select>
          </span>
        </label>
        <div className="quick-percent" role="group" aria-label="Order amount percentage">
          {[0.25, 0.5, 0.75, 1].map((fraction) => (
            <button
              key={fraction}
              type="button"
              disabled={maxDisabled}
              onClick={() => fillFraction(fraction)}
            >
              {fraction * 100}%
            </button>
          ))}
        </div>
        <div className="balance-row">
          <span className="muted small">
            Avbl{" "}
            <span
              className="mono"
              title={
                enforced && spendBalance
                  ? `${formatAmount(spendBalance.free)} ${spendAsset}`
                  : undefined
              }
            >
              {!desk.assets
                ? "—"
                : enforced && spendBalance
                  ? `${formatAmountCompact(spendBalance.free)} ${spendAsset}`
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
        {isDelivery ? (
          <>
            {deliveryBaseNotional !== null && Number(deliveryBaseNotional) > 0 ? (
              <div className="total-row">
                <span className="muted small">
                  {deliveryTerms ? "Notional (base)" : "Est. notional (base)"}
                </span>
                <span className="num">
                  {formatAmount(deliveryBaseNotional)} {deliveryAsset}
                </span>
              </div>
            ) : null}
            {!form.reduceOnly &&
            deliveryInitialMargin !== null &&
            Number(deliveryInitialMargin) > 0 ? (
              <div className="total-row">
                <span className="muted small">
                  {deliveryTerms ? "Initial margin" : "Est. initial margin"}
                </span>
                <span className="num">
                  {formatAmount(deliveryInitialMargin)} {deliveryAsset}
                </span>
              </div>
            ) : null}
          </>
        ) : total !== null && Number.isFinite(total) ? (
          <div className="total-row">
            <span className="muted small">{isPerp ? "Cost" : "Total"}</span>
            <span className="num">{formatSymbolQuote(String(total), display)} {quote}</span>
          </div>
        ) : null}

        {isDelivery && deliveryTerms ? (
          <div className="perp-terms">
            <div>
              <span>{form.reduceOnly ? "Reduce-only" : "Position"}</span>
              <strong>
                {form.reduceOnly
                  ? "yes"
                  : deliveryTerms.position.charAt(0).toUpperCase() +
                    deliveryTerms.position.slice(1)}
              </strong>
            </div>
            <div>
              <span>Leverage</span>
              <strong>{deliveryTerms.leverage}x</strong>
            </div>
            {!form.reduceOnly ? (
              <div>
                <span>Initial margin (inverse)</span>
                <strong>
                  {formatAmount(deliveryTerms.initial_margin)} {deliveryTerms.fee.asset}
                </strong>
              </div>
            ) : null}
            <div>
              <span>Notional (base)</span>
              <strong>
                {formatAmount(deliveryTerms.notional_base)} {deliveryTerms.fee.asset}
              </strong>
            </div>
            <div>
              <span>Multiplier</span>
              <strong>
                {formatAmount(deliveryTerms.multiplier)} {quote}/contract
              </strong>
            </div>
            <div>
              <span>Fee</span>
              <strong>
                {formatAmount(deliveryTerms.fee.amount)} {deliveryTerms.fee.asset}
              </strong>
            </div>
          </div>
        ) : isPerp && preview.perpetual ? (
          <div className="perp-terms">
            <div>
              <span>{form.reduceOnly ? "Reduce-only" : "Position"}</span>
              <strong>
                {form.reduceOnly
                  ? "yes"
                  : preview.perpetual.position.charAt(0).toUpperCase() +
                    preview.perpetual.position.slice(1)}
              </strong>
            </div>
            {!form.reduceOnly ? (
              <>
                <div>
                  <span>Initial margin</span>
                  <strong>
                    {formatAmount(preview.perpetual.initial_margin)}{" "}
                    {preview.perpetual.fee.asset}
                  </strong>
                </div>
                <div>
                  <span>Notional</span>
                  <strong>
                    {formatAmount(preview.perpetual.notional)} {preview.perpetual.fee.asset}
                  </strong>
                </div>
              </>
            ) : null}
            <div>
              <span>Fee</span>
              <strong>
                {formatAmount(preview.perpetual.fee.amount)} {preview.perpetual.fee.asset}
              </strong>
            </div>
          </div>
        ) : null}

        <details className="advanced">
          <summary className="muted small">{isDerivative ? "Advanced — TIF, post-only, fees" : "Advanced — TIF, post-only, iceberg, stop, fees"}</summary>
          <div className="advanced-body">
            {!(isDerivative && form.conditional && form.type === "Market") ? (
              <>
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
              </>
            ) : null}
            {form.type === "Limit" ? (
              <>
                <label className="check">
                  <input type="checkbox" checked={form.postOnly} onChange={(event) => update("postOnly", event.target.checked)} />
                  Post-only (maker only, refuses to cross)
                </label>
                {!isDerivative ? (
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
            {!isDerivative ? (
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
              {isDerivative
                ? form.reduceOnly
                  ? "Estimated fee"
                  : isDelivery
                    ? "Estimated margin + fee (inverse)"
                    : "Estimated margin + fee"
                : "Estimated freeze"}
            </span>
            <span className="freeze-value mono">
              {form.reduceOnly && estimateFee
                ? `${estimateFee.amount} ${estimateFee.asset}`
                : preview.freeze
                  ? `${preview.freeze.amount} ${preview.freeze.asset}`
                  : estimateFee
                    ? `${estimateFee.amount} ${estimateFee.asset}`
                    : "—"}
            </span>
          </div>
          <div className="muted small">
            {preview.error
              ? humanizeDeskError(preview.error)
              : preview.freeze
                ? debug
                  ? `${preview.maker ? "worst-case maker" : "taker"} · ${preview.freeze.basis} · fee ${percent(preview.freeze.fee_rate)} · ref ${preview.freeze.reference_price}`
                  : `${preview.maker ? "worst-case maker" : "taker"} estimate from the current book`
                : "Fill the ticket to preview the order-system freeze."}
          </div>
          <div className="muted small">
            {isDelivery
              ? `${base} collateral · inverse coin-margined · held by the delivery ledger`
              : isPerp
                ? "isolated margin · held by the perp ledger"
                : desk.assets?.ledger
                  ? "ledger-backed · funds reserved by the spot ledger"
                  : "demo estimate · engine holds no balances"}
          </div>
        </div>

        <button
          type="submit"
          className={`submit ${form.side === "Buy" ? "buy" : "sell"}`}
          disabled={submitting || tradingBlocked || confirmation !== null}
        >
          {submitting ? "Submitting…" : `Review ${form.side === "Buy" ? "Buy" : "Sell"} ${isDelivery ? "contracts" : base}${isDerivative ? ` · ${form.leverage}x` : ""}`}
        </button>
        </fieldset>
        {confirmation ? (
          <section className="order-confirm" aria-label="Order confirmation">
            <div className="order-confirm-head">
              <strong>Confirm {confirmation.kind === "conditional" ? "conditional order" : "order"}</strong>
              <span className="muted small">Review the exact terms before posting</span>
            </div>
            <dl className="order-confirm-lines">
              {confirmation.lines.map(([label, value]) => (
                <div key={label}>
                  <dt>{label}</dt>
                  <dd className="mono">{value}</dd>
                </div>
              ))}
            </dl>
            <div className="order-confirm-actions">
              <button
                type="button"
                className="ghost"
                disabled={submitting}
                onClick={() => setConfirmation(null)}
              >
                Edit
              </button>
              <button
                type="button"
                className={`submit ${confirmation.side === "Buy" ? "buy" : "sell"}`}
                disabled={submitting}
                onClick={() => void executeConfirmation()}
              >
                {submitting ? "Submitting…" : `Confirm ${confirmation.side} ${confirmation.symbol}`}
              </button>
            </div>
          </section>
        ) : null}
      </form>

      {result ? (
        <div
          className={`result-banner ${result.ok ? "good" : "bad"}`}
          role="status"
          aria-live="polite"
        >
          <strong>{result.title}</strong>
          <span>{result.text}</span>
        </div>
      ) : null}
    </div>
  );
}
