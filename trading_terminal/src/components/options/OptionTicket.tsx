// Option ticket: contract + mark strip, buy/sell, limit/TIF, sell margin
// quote, account health and expiry payoff. Orders reserve premium/stress IM
// in the options ledger and return a durable 202 intent; the panel polls the
// intent until the dispatcher binds it.

import { useEffect, useMemo, useRef, useState } from "react";
import {
  getOptionMarginQuote,
  getOptionOrder,
  newOptionClientId,
  placeOptionOrder,
  transferOptionCollateral,
  type OptionCollateralResult,
  type OptionContract,
  type OptionMarginMode,
  type OptionMarginQuote,
  type OptionSide,
  type OptionChainRow,
  type OptionStateView,
  type OptionMark,
} from "../../lib/options";
import type { DeskTarget } from "../../lib/types";
import {
  fixed,
  greek,
  orderStateLabel,
  percent,
  ratio,
  usd,
} from "../../lib/optionFormat";
import { PayoffChart } from "./PayoffChart";

export interface TicketSeed {
  side: OptionSide;
  price: string;
  nonce: number;
  volume?: string;
  reduceOnly?: boolean;
}

interface Props {
  target: DeskTarget | null;
  contract: OptionContract | null;
  row: OptionChainRow | null;
  state: OptionStateView | null;
  mark: OptionMark | null;
  userId: number;
  seed: TicketSeed | null;
  marginSeed?: { nonce: number } | null;
  sheetOpen?: boolean;
  onSheetClose?: () => void;
  underlyingPrice: number | null;
  onPlaced: () => void;
  onMarginDone?: () => void;
}

const SETTLE_TIF = ["GTC", "IOC", "FOK"] as const;

function allowedRisk(status: string | undefined): boolean {
  return status === "trading" || status === "listed";
}

/// Split a plain decimal string into unscaled digits and a scale.
function decimalParts(value: string): { digits: bigint; scale: number } | null {
  const match = /^(\d*)(?:\.(\d*))?$/.exec(value.trim());
  if (!match) return null;
  const whole = match[1] ?? "";
  const fraction = match[2] ?? "";
  if (!whole && !fraction) return null;
  return { digits: BigInt((whole || "0") + fraction), scale: fraction.length };
}

/// Round a decimal string to the nearest multiple of `tick`.
///
/// The ledger rejects an option price that is not an exact tick multiple, and
/// the pricer mark carries all 18 decimals. Snap seeds and hand-typed prices
/// before quoting or submitting so a mark-derived close is accepted.
function snapToTick(value: string, tick: string | undefined): string {
  if (!tick) return value;
  const amount = decimalParts(value);
  const step = decimalParts(tick);
  if (!amount || !step || step.digits <= 0n) return value;
  const scale = Math.max(amount.scale, step.scale);
  const scaledAmount = amount.digits * 10n ** BigInt(scale - amount.scale);
  const scaledStep = step.digits * 10n ** BigInt(scale - step.scale);
  const snapped = ((scaledAmount + scaledStep / 2n) / scaledStep) * scaledStep;
  const digits = snapped.toString().padStart(scale + 1, "0");
  const whole = digits.slice(0, digits.length - scale) || "0";
  const fraction = scale > 0 ? digits.slice(digits.length - scale).replace(/0+$/, "") : "";
  return fraction ? `${whole}.${fraction}` : whole;
}

export function OptionTicket({
  target,
  contract,
  row,
  state,
  mark,
  userId,
  seed,
  marginSeed,
  sheetOpen,
  onSheetClose,
  underlyingPrice,
  onPlaced,
  onMarginDone,
}: Props) {
  const [side, setSide] = useState<OptionSide>("Buy");
  const [price, setPrice] = useState("");
  const [volume, setVolume] = useState("1");
  const [tif, setTif] = useState<(typeof SETTLE_TIF)[number]>("GTC");
  const [postOnly, setPostOnly] = useState(false);
  const [reduceOnly, setReduceOnly] = useState(false);
  const [marginMode, setMarginMode] = useState<OptionMarginMode>("standard");
  const [leverage, setLeverage] = useState(1);
  const [quote, setQuote] = useState<OptionMarginQuote | null>(null);
  const [quoteError, setQuoteError] = useState<string | null>(null);
  const [quoting, setQuoting] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; title: string; text: string } | null>(null);
  const [showMargin, setShowMargin] = useState(false);
  const [seedNote, setSeedNote] = useState<string | null>(null);
  const lastContract = useRef<number | null>(null);
  const lastSeed = useRef<number | null>(null);
  const quoteGeneration = useRef(0);

  const right = contract?.right ?? (row?.option_side === "PUT" ? "put" : "call");
  const multiplier = Number(contract?.multiplier ?? 100);
  const status = contract?.status;
  const markTs = mark?.underlyingTsMs || mark?.tsMs || row?.tsMs || 0;
  const stale = markTs > 0 && Date.now() - markTs > 5000;
  const account = state?.account ?? null;
  const risk = state?.margin ?? null;
  const available = Number(account?.available ?? 0);
  const closeOnly = risk?.close_only === true;
  const maxLeverage = Math.max(1, contract?.maxLeverage ?? 5);
  const minOrder = Number(contract?.minOrder ?? 1);
  const maxOrder = Number(contract?.maxOrder ?? 1_000_000);
  const priceTick = contract?.priceTick;
  const snappedPrice = snapToTick(price, priceTick);

  // A contract change seeds the price from the mark; a chain click passes the
  // clicked bid/ask, and the nonce lets the same price re-seed the ticket.
  useEffect(() => {
    if (!contract) return;
    if (lastContract.current !== contract.contractId) {
      lastContract.current = contract.contractId;
      setSide(seed?.side ?? "Buy");
      setPrice(snapToTick(seed?.price || row?.mark || row?.last || "", contract.priceTick));
      setVolume(String(Math.max(minOrder || 1, 1)));
      setLeverage(Math.min(5, maxLeverage));
      setReduceOnly(false);
      setResult(null);
      setSeedNote(null);
    }
  }, [contract, seed, row, minOrder, maxLeverage]);

  useEffect(() => {
    if (!seed || !contract) return;
    if (lastSeed.current === seed.nonce) return;
    lastSeed.current = seed.nonce;
    setSide(seed.side);
    setPrice(snapToTick(seed.price || row?.mark || "", contract.priceTick));
    if (seed.volume) setVolume(seed.volume);
    if (seed.reduceOnly !== undefined) setReduceOnly(seed.reduceOnly);
    setSeedNote(
      seed.reduceOnly
        ? `Close pre-filled: ${seed.side} ${seed.volume ?? volume} reduce-only. Review and submit below.`
        : null,
    );
  }, [seed, contract, row]);

  useEffect(() => {
    setLeverage((current) => Math.min(Math.max(1, current), maxLeverage));
  }, [maxLeverage]);

  useEffect(() => {
    if (!marginSeed) return;
    setShowMargin(true);
    setResult(null);
  }, [marginSeed?.nonce]);

  // The ticket sits in a scrollable right column; bring the margin panel into
  // view after it renders instead of leaving it below the fold.
  useEffect(() => {
    if (!showMargin) return;
    const frame = requestAnimationFrame(() => {
      const panel = document.querySelector<HTMLElement>(".option-margin-panel");
      if (!panel) return;
      // Scroll the actual scroll container. The page column scrolls at
      // <=1200px; the ticket itself scrolls on wider layouts.
      let parent = panel.parentElement;
      let scroller: HTMLElement | null = null;
      while (parent) {
        const style = getComputedStyle(parent);
        if (
          /(auto|scroll)/.test(style.overflowY) &&
          parent.scrollHeight > parent.clientHeight
        ) {
          scroller = parent;
          break;
        }
        parent = parent.parentElement;
      }
      if (scroller) {
        const top =
          scroller.scrollTop +
          panel.getBoundingClientRect().top -
          scroller.getBoundingClientRect().top -
          8;
        scroller.scrollTo({ top: Math.max(0, top), behavior: "auto" });
      } else {
        panel.scrollIntoView({ behavior: "smooth", block: "start" });
      }
      const input = panel.querySelector("input");
      if (input instanceof HTMLInputElement) input.focus({ preventScroll: true });
    });
    return () => cancelAnimationFrame(frame);
  }, [showMargin, marginSeed?.nonce]);

  const priceValue = Number(snappedPrice);
  const volumeValue = Number(volume);
  const validShape =
    Number.isFinite(priceValue) &&
    priceValue > 0 &&
    Number.isFinite(volumeValue) &&
    volumeValue >= (Number.isFinite(minOrder) ? minOrder : 0) &&
    volumeValue <= (Number.isFinite(maxOrder) ? maxOrder : Number.POSITIVE_INFINITY);

  // Debounced ledger margin quote. The quote also fixes the risk epoch the
  // order must present, so a stale mark cannot silently place at new margin.
  useEffect(() => {
    quoteGeneration.current += 1;
    const generation = quoteGeneration.current;
    setQuote(null);
    setQuoteError(null);
    if (!target || !contract || !validShape || userId < 0) {
      setQuoting(false);
      return;
    }
    if (!reduceOnly && !allowedRisk(status)) {
      setQuoteError(`contract ${status ?? "unknown"} is not accepting new risk`);
      return;
    }
    const timer = setTimeout(() => {
      setQuoting(true);
      getOptionMarginQuote({
        target: target.id,
        userId,
        side,
        price: snappedPrice,
        volume,
        reduceOnly,
        marginMode,
        leverage,
      })
        .then((next) => {
          if (generation !== quoteGeneration.current) return;
          setQuote(next);
          setQuoteError(null);
        })
        .catch((error) => {
          if (generation !== quoteGeneration.current) return;
          setQuote(null);
          setQuoteError(error instanceof Error ? error.message : String(error));
        })
        .finally(() => {
          if (generation === quoteGeneration.current) setQuoting(false);
        });
    }, 280);
    return () => clearTimeout(timer);
  }, [
    target,
    contract,
    userId,
    side,
    snappedPrice,
    volume,
    reduceOnly,
    marginMode,
    leverage,
    validShape,
    status,
  ]);

  const submitBlocked = useMemo(() => {
    if (!target) return "no options target";
    if (!contract) return "no contract selected";
    if (!validShape) return "enter a valid price and contract quantity";
    if (!allowedRisk(status) && !reduceOnly) return "contract is not trading";
    if (closeOnly && !reduceOnly) return "account is close-only; reduce-only is allowed";
    if (quoting) return "quoting margin…";
    if (quoteError) return quoteError;
    if (!quote) return "margin quote unavailable";
    if (side === "Sell" && quote.required_hold && Number(quote.required_hold) > available) {
      return "insufficient collateral for the initial margin + fee";
    }
    if (side === "Buy" && quote.required_hold && Number(quote.required_hold) > available) {
      return "insufficient collateral for the premium + fee";
    }
    if (stale && !reduceOnly) return "mark is stale; wait for a fresh checkpoint";
    return null;
  }, [
    target,
    contract,
    validShape,
    status,
    closeOnly,
    quoting,
    quoteError,
    quote,
    side,
    available,
    stale,
    reduceOnly,
  ]);

  const submit = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!target || !contract) return;
    if (submitBlocked) {
      setResult({ ok: false, title: "Ticket blocked", text: submitBlocked });
      return;
    }
    setSubmitting(true);
    setResult(null);
    try {
      const response = await placeOptionOrder({
        user_id: userId,
        target: target.id,
        side,
        price: snappedPrice,
        volume,
        reduce_only: reduceOnly,
        margin_mode: marginMode,
        leverage,
        // A reduce-only order cannot add risk, so it must not fail just
        // because the pricer epoch advanced while the ticket was reviewed.
        expected_risk_epoch: reduceOnly ? 0 : quote?.risk_epoch,
        // The ledger caps only the opening short's initial margin; a buy's
        // initial_margin field is the full notional while required_hold is
        // just premium + fee. Sending required_hold for a buy rejects it as
        // quote_exceeded.
        max_initial_margin:
          side === "Sell" && !reduceOnly ? quote?.required_hold : undefined,
        client_order_id: newOptionClientId(),
        tif,
        post_only: postOnly,
        wait_ms: 0,
      });
      let finalState = response.state;
      let engineSequence = response.engine_sequence;
      const orderId = response.order_id || response.intent_id;
      for (let attempt = 0; attempt < 40; attempt += 1) {
        if (!finalState.startsWith("pending")) break;
        await new Promise((resolve) => setTimeout(resolve, 250));
        try {
          const view = await getOptionOrder(target.id, orderId);
          finalState = view.order.state;
          engineSequence = view.order.engine_sequence;
          if (!normalizeState(finalState).startsWith("pending")) break;
        } catch {
          // The dispatcher may bind the intent between polls.
        }
      }
      const rejected = finalState === "Rejected" || finalState === "rejected";
      setResult({
        ok: !rejected,
        title: `${orderStateLabel(finalState)} · ${orderId}`,
        text:
          engineSequence !== null && engineSequence !== undefined
            ? `engine sequence ${engineSequence}`
            : response.message,
      });
      setSeedNote(null);
      onPlaced();
    } catch (error) {
      setResult({
        ok: false,
        title: "Order rejected",
        text: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setSubmitting(false);
    }
  };

  const fillMax = () => {
    if (!quote) return;
    const max = Number(quote.max_contracts);
    if (!Number.isFinite(max) || max <= 0) return;
    setVolume(String(Math.floor(max)));
  };

  const maxContracts = quote ? Number(quote.max_contracts) : null;
  const health = Number(risk?.health ?? 0);
  const healthTone = health <= 0 ? "" : health < 1.1 ? "sell" : health < 1.3 ? "warn" : "buy";

  return (
    <aside className={`panel options-ticket ${sheetOpen ? "sheet-open" : ""}`}>
      <div className="option-contract-head">
        <div>
          <div className="option-contract-title">
            <strong className="mono">{row?.symbol ?? contract?.symbol ?? "Select a contract"}</strong>
            <span className={`badge ${right === "call" ? "buy" : "sell"}`}>
              {right.toUpperCase()}
            </span>
          </div>
          <div className="muted small">
            {contract
              ? `strike ${fixed(contract.strike, 2)} · ${new Date(contract.expiryTs).toISOString().slice(0, 10)} · ×${contract.multiplier}`
              : "click a chain row to select"}
          </div>
        </div>
        <div className="option-contract-actions">
          <span className={`badge ${status === "trading" ? "good" : "warn"}`}>
            {status ?? "—"}
          </span>
          {onSheetClose ? (
            <button
              type="button"
              className={`options-sheet-close ${sheetOpen ? "visible" : ""}`}
              onClick={onSheetClose}
              aria-label="Close trade panel"
            >
              ✕
            </button>
          ) : null}
        </div>
      </div>

      <div className="option-mark-strip">
        <div>
          <span className="muted small">Mark</span>
          <strong className="mono">{mark ? fixed(mark.markPrice, 4) : row ? fixed(row.mark, 4) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">Last</span>
          <strong className="mono">{row ? fixed(row.last, 4) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">IV</span>
          <strong className="mono">{mark ? percent(mark.markIV) : row ? percent(row.iv) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">Δ</span>
          <strong className="mono">{mark ? greek(mark.delta) : row ? greek(row.greeks.delta) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">Γ</span>
          <strong className="mono">{mark ? greek(mark.gamma) : row ? greek(row.greeks.gamma) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">Vega</span>
          <strong className="mono">{mark ? greek(mark.vega) : row ? greek(row.greeks.vega) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">Theta</span>
          <strong className="mono">{mark ? greek(mark.theta) : row ? greek(row.greeks.theta) : "—"}</strong>
        </div>
      </div>
      {stale ? <div className="option-stale">Mark is stale; new risk is disabled until a fresh checkpoint.</div> : null}

      <div className="ticket-account">
        <span className="muted small">user {userId}</span>
        <span className="muted small">Options · USD collateral</span>
      </div>

      <form className="option-ticket-form" onSubmit={submit}>
        <div className="side-tabs">
          <button
            type="button"
            className={`side-tab buy ${side === "Buy" ? "active" : ""}`}
            onClick={() => setSide("Buy")}
          >
            Buy
          </button>
          <button
            type="button"
            className={`side-tab sell ${side === "Sell" ? "active" : ""}`}
            onClick={() => setSide("Sell")}
          >
            Sell / Write
          </button>
        </div>

        <label className="line-field">
          <span className="line-label">Limit price</span>
          <input
            value={price}
            inputMode="decimal"
            placeholder={contract?.priceTick ?? ""}
            onChange={(event) => setPrice(event.target.value)}
            onBlur={() => setPrice(snapToTick(price, priceTick))}
          />
          <span className="line-unit">USD</span>
        </label>

        <div className="options-quick-prices">
          <button type="button" disabled={!row || Number(row.bid) <= 0} onClick={() => setPrice(snapToTick(row?.bid ?? "", priceTick))}>
            Bid
          </button>
          <button type="button" disabled={!row || Number(row.mark) <= 0} onClick={() => setPrice(snapToTick(row?.mark ?? "", priceTick))}>
            Mark
          </button>
          <button type="button" disabled={!row || Number(row.ask) <= 0} onClick={() => setPrice(snapToTick(row?.ask ?? "", priceTick))}>
            Ask
          </button>
        </div>

        <label className="line-field">
          <span className="line-label">Contracts</span>
          <input
            value={volume}
            inputMode="decimal"
            placeholder={contract?.qtyStep ?? "1"}
            onChange={(event) => setVolume(event.target.value)}
          />
          <span className="line-unit">
            <button type="button" className="max-button" disabled={!quote || maxContracts === null} onClick={fillMax}>
              Max
            </button>
          </span>
        </label>

        <div className="option-account-strip">
          <div>
            <span className="muted small">Available</span>
            <strong className="mono">{usd(account?.available ?? 0)} USD</strong>
          </div>
          <div>
            <span className="muted small">Held</span>
            <strong className="mono">{usd(account?.held ?? 0)} USD</strong>
          </div>
          <div>
            <span className="muted small">Free margin</span>
            <strong className="mono">{risk ? usd(risk.free_margin) : "—"}</strong>
          </div>
          <div>
            <span className="muted small">Health</span>
            <strong className={`mono ${healthTone}`}>{risk ? ratio(risk.health) : "—"}</strong>
          </div>
          <div className="option-account-actions">
            <button type="button" className="ghost" onClick={() => setShowMargin((value) => !value)}>
              {showMargin ? "Hide margin" : "Add margin"}
            </button>
            <span className="muted small">USD collateral</span>
          </div>
        </div>

        {seedNote ? <div className="option-seed-note">{seedNote}</div> : null}

        {showMargin ? (
          <OptionMarginPanel
            target={target}
            userId={userId}
            available={available}
            directionLabel={side}
            maxLeverage={maxLeverage}
            onUseLeverage={(value) => setLeverage(Math.max(1, Math.min(maxLeverage, value)))}
            onClose={() => setShowMargin(false)}
            onDone={() => {
              onMarginDone?.();
              onPlaced();
            }}
          />
        ) : null}

        {side === "Sell" ? (
          <>
            <label className="line-field">
              <span className="line-label">Margin</span>
              <select
                value={marginMode}
                onChange={(event) => setMarginMode(event.target.value as OptionMarginMode)}
              >
                <option value="standard">Standard</option>
                <option value="market_maker">Market maker</option>
              </select>
              <span className="line-unit">mode</span>
            </label>
            <label className="line-field">
              <span className="line-label">Leverage</span>
              <input
                type="range"
                min={1}
                max={maxLeverage}
                step={1}
                value={leverage}
                onChange={(event) => setLeverage(Math.max(1, Math.min(maxLeverage, Number(event.target.value))))}
              />
              <span className="line-unit mono">{leverage}x</span>
            </label>
          </>
        ) : null}

        <div className="options-order-options">
          <label className="line-field">
            <span className="line-label">TIF</span>
            <select
              value={tif}
              onChange={(event) => {
                const next = event.target.value as typeof tif;
                setTif(next);
                if (next !== "GTC") setPostOnly(false);
              }}
            >
              {SETTLE_TIF.map((value) => (
                <option key={value} value={value}>
                  {value}
                </option>
              ))}
            </select>
            <span className="line-unit" />
          </label>
          <label className="check">
            <input
              type="checkbox"
              checked={postOnly}
              disabled={tif !== "GTC"}
              onChange={(event) => setPostOnly(event.target.checked)}
            />
            Post-only
          </label>
          <label className="check">
            <input type="checkbox" checked={reduceOnly} onChange={(event) => setReduceOnly(event.target.checked)} />
            Reduce-only
          </label>
        </div>

        {quote ? (
          <div className="option-quote">
            <div>
              <span className="muted small">{side === "Buy" ? "Premium" : "Premium received"}</span>
              <strong className="mono">{usd(quote.premium)} USD</strong>
            </div>
            <div>
              <span className="muted small">Fee</span>
              <strong className="mono">{usd(quote.fee)} USD</strong>
            </div>
            <div>
              <span className="muted small">Required hold</span>
              <strong className="mono">{usd(quote.required_hold)} USD</strong>
            </div>
            {side === "Sell" ? (
              <>
                <div>
                  <span className="muted small">Initial margin</span>
                  <strong className="mono">{usd(quote.initial_margin)} USD</strong>
                </div>
                <div>
                  <span className="muted small">Maintenance</span>
                  <strong className="mono">{usd(quote.maintenance_margin)} USD</strong>
                </div>
                <div>
                  <span className="muted small">Effective leverage</span>
                  <strong className="mono">{ratio(quote.effective_leverage)}x</strong>
                </div>
              </>
            ) : null}
            <div>
              <span className="muted small">Max contracts</span>
              <strong className="mono">{fixed(quote.max_contracts, 0)}</strong>
            </div>
            <div>
              <span className="muted small">Risk epoch</span>
              <strong className="mono">{quote.risk_epoch}</strong>
            </div>
          </div>
        ) : (
          <div className={`option-quote-placeholder ${quoteError ? "bad" : ""}`}>
            {quoting
              ? "Quoting stress margin…"
              : quoteError ?? "Enter a price and quantity to quote margin."}
          </div>
        )}

        {contract ? (
          <PayoffChart
            side={side}
            right={right}
            strike={Number(contract.strike)}
            premium={Number.isFinite(priceValue) ? priceValue : 0}
            multiplier={multiplier}
            contracts={Number.isFinite(volumeValue) ? volumeValue : 0}
            underlying={underlyingPrice}
          />
        ) : null}

        <button
          type="submit"
          className={`submit ${side === "Buy" ? "buy" : "sell"}`}
          disabled={submitting || submitBlocked !== null}
          title={submitBlocked ?? undefined}
        >
          {submitting
            ? "Submitting…"
            : `${side === "Buy" ? "Buy" : "Sell / Write"} ${right.toUpperCase()}`}
        </button>
        {submitBlocked ? <div className="option-submit-reason muted small">{submitBlocked}</div> : null}
      </form>

      {result ? (
        <div className={`result-banner ${result.ok ? "good" : "bad"}`} aria-live="polite">
          <strong>{result.title}</strong>
          <span>{result.text}</span>
        </div>
      ) : null}

      <div className="option-ticket-foot muted small">
        {state?.margin
          ? `Account health ${ratio(state.margin.health)} · risk epoch ${state.margin.risk_epoch}`
          : "No options margin record yet."}
      </div>
    </aside>
  );
}

function OptionMarginPanel({
  target,
  userId,
  available,
  directionLabel,
  maxLeverage,
  onUseLeverage,
  onClose,
  onDone,
}: {
  target: DeskTarget | null;
  userId: number;
  available: number;
  directionLabel: OptionSide;
  maxLeverage: number;
  onUseLeverage: (leverage: number) => void;
  onClose: () => void;
  onDone: () => void;
}) {
  const [direction, setDirection] = useState<"deposit" | "withdraw">("deposit");
  const [amount, setAmount] = useState("1000");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<OptionCollateralResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [leverSet, setLeverSet] = useState<number | null>(null);
  const amountValue = Number(amount);
  const valid = Number.isFinite(amountValue) && amountValue > 0;
  const leverChoices = [1, 2, 5, 8].filter((value) => value <= Math.max(1, maxLeverage));

  const submit = async () => {
    if (!target) {
      setError("no options target");
      return;
    }
    if (!valid) {
      setError("enter a positive USD amount");
      return;
    }
    setBusy(true);
    setError(null);
    setResult(null);
    try {
      const next = await transferOptionCollateral({
        target: target.id,
        userId,
        direction,
        amount,
        clientTransferId: newOptionClientId(),
      });
      setResult(next);
      setError(null);
      // The bridge worker usually completes in under a second; refresh the
      // account/portfolio a moment later so the Transactions tab catches up.
      window.setTimeout(onDone, 1_200);
    } catch (submitError) {
      setError(submitError instanceof Error ? submitError.message : String(submitError));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="option-margin-panel">
      <div className="option-margin-head">
        <strong>Add margin / collateral</strong>
        <button type="button" className="ghost" onClick={onClose} aria-label="Close margin panel">
          ✕
        </button>
      </div>
      <p className="muted small">
        Deposit USD from the spot account into options collateral, or withdraw available
        collateral back to spot. The bridge worker completes the transfer; this ticket is{" "}
        {directionLabel.toLowerCase()} side.
      </p>
      <div className="options-quick-prices">
        <button
          type="button"
          className={direction === "deposit" ? "active" : ""}
          onClick={() => setDirection("deposit")}
        >
          Deposit
        </button>
        <button
          type="button"
          className={direction === "withdraw" ? "active" : ""}
          onClick={() => setDirection("withdraw")}
        >
          Withdraw
        </button>
      </div>
      <label className="line-field">
        <span className="line-label">Amount</span>
        <input
          value={amount}
          inputMode="decimal"
          onChange={(event) => setAmount(event.target.value)}
          placeholder="1000"
        />
        <span className="line-unit">USD</span>
      </label>
      <div className="option-margin-meta muted small">
        <span>Options available {usd(available)} USD</span>
        <span>Fee 0 · bridge settlement</span>
      </div>
      <button
        type="button"
        className={`submit ${direction === "deposit" ? "buy" : "sell"}`}
        disabled={busy || !valid || !target}
        onClick={() => void submit()}
      >
        {busy ? "Submitting…" : direction === "deposit" ? "Deposit USD" : "Withdraw USD"}
      </button>
      <div className="option-margin-leverage">
        <span className="muted small">Reduce new-order leverage</span>
        <div className="options-quick-prices">
          {leverChoices.map((value) => (
            <button
              key={value}
              type="button"
              className={leverSet === value ? "active" : ""}
              onClick={() => {
                onUseLeverage(value);
                setLeverSet(value);
              }}
            >
              {value}x
            </button>
          ))}
        </div>
        <span className="muted small">
          A position keeps the leverage it opened with; extra collateral raises account health.
        </span>
      </div>
      {result ? (
        <div className="option-margin-result">
          <span className={`badge ${result.state === "complete" ? "good" : "warn"}`}>
            {result.state}
          </span>
          <span className="mono small">{result.transfer_id}</span>
          <span className="muted small">
            {result.direction} · asset {result.asset} · the Transactions tab follows the bridge.
          </span>
        </div>
      ) : null}
      {error ? <div className="option-quote-placeholder bad">{error}</div> : null}
    </div>
  );
}

function normalizeState(value: string): string {
  return value.replace(/[A-Z]/g, (letter) => `_${letter.toLowerCase()}`).replace(/^_/, "");
}
