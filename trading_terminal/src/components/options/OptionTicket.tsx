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
  type OptionOrderView,
} from "../../lib/options";
import type { DeskTarget } from "../../lib/types";
import { useNotifications } from "../../hooks/useNotifications";
import { humanizeDeskError } from "../../lib/deskErrors";
import { floorDecimal } from "../../lib/decimal";
import {
  greek,
  ivLabel,
  leverageLabel,
  orderStateLabel,
  ratio,
  usd,
} from "../../lib/optionFormat";
import {
  floorMaxAmount,
  friendlyTransferError,
  legStateLabel,
  transferStateTone,
  validateTransferAmount,
} from "../../lib/transfers";
import {
  displayForOptionContract,
  formatSymbolPrice,
  formatSymbolQuantity,
} from "../../lib/symbolFormat";
import {
  lifecycleBlockingNotice,
  optionStatusAllowsNewRisk,
  optionStatusAllowsReduction,
  optionStatusLabel,
  optionStatusTone,
  optionTradingStatusLabel,
  resolveOptionLifecycle,
  stricterOptionStatus,
} from "../../lib/historicalOptions";
import {
  formatQuoteAge,
  placeWithStaleRiskRetry,
  QUOTE_REFRESH_MS,
  QUOTE_STALE_AGE_MS,
  quoteAgeMs,
  STALE_RISK_RETRIED_COPY,
} from "../../lib/optionQuote";
import { snapToTick } from "../../lib/optionTicket";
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
  orders?: OptionOrderView[];
  mark: OptionMark | null;
  userId: number;
  seed: TicketSeed | null;
  marginSeed?: { nonce: number } | null;
  sheetOpen?: boolean;
  /** Clock used to resolve lifecycle cutoffs/expiry status. */
  now?: number;
  onSheetClose?: () => void;
  underlyingPrice: number | null;
  spotBalance?: string | null;
  onPlaced: () => void;
  onMarginDone?: () => void;
  /** Shown when an explicit selection no longer maps to a listed target. */
  blockedNotice?: string | null;
}

const SETTLE_TIF = ["GTC", "IOC", "FOK"] as const;

function allowedRisk(status: Parameters<typeof optionStatusAllowsNewRisk>[0]): boolean {
  return optionStatusAllowsNewRisk(status);
}

export function OptionTicket({
  target,
  contract,
  row,
  state,
  orders = [],
  mark,
  userId,
  seed,
  marginSeed,
  sheetOpen,
  now = Date.now(),
  onSheetClose,
  underlyingPrice,
  spotBalance = null,
  onPlaced,
  onMarginDone,
  blockedNotice = null,
}: Props) {
  const { notify } = useNotifications();
  const [side, setSide] = useState<OptionSide>("Buy");
  const [price, setPrice] = useState("");
  const [volume, setVolume] = useState("1");
  const [tif, setTif] = useState<(typeof SETTLE_TIF)[number]>("GTC");
  const [postOnly, setPostOnly] = useState(false);
  const [reduceOnly, setReduceOnly] = useState(false);
  const [marginMode, setMarginMode] = useState<OptionMarginMode>("standard");
  const [leverage, setLeverage] = useState(1);
  const [quote, setQuote] = useState<OptionMarginQuote | null>(null);
  const [quoteFetchedAt, setQuoteFetchedAt] = useState<number | null>(null);
  const [quoteNow, setQuoteNow] = useState(() => Date.now());
  const [quoteError, setQuoteError] = useState<string | null>(null);
  const [quoting, setQuoting] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [result, setResult] = useState<{
    ok: boolean;
    title: string;
    text: string;
    orderId?: string;
  } | null>(null);
  const [showMargin, setShowMargin] = useState(false);
  const [seedNote, setSeedNote] = useState<string | null>(null);
  const lastContract = useRef<number | null>(null);
  const lastSeed = useRef<number | null>(null);
  const quoteGeneration = useRef(0);

  const right = contract?.right ?? (row?.option_side === "PUT" ? "put" : "call");
  const display = displayForOptionContract(contract);
  const displaySymbol =
    row?.symbol?.trim() ||
    contract?.symbol?.trim() ||
    target?.options_symbol?.trim() ||
    "options contract";
  const multiplier = Number(contract?.multiplier ?? 100);
  const markTs = mark?.underlyingTsMs || mark?.tsMs || row?.tsMs || 0;
  const stale = markTs > 0 && Date.now() - markTs > 5000;
  const account = state?.account ?? null;
  const risk = state?.margin ?? null;
  const available = Number(account?.available ?? 0);
  const closeOnly = risk?.close_only === true;
  // The BFF/LiveContract phase, the replicated contract status and the
  // discovery tradingStatus together determine the lifecycle state (#64b).
  // Only `trading` accepts new risk; CloseOnly/ExpiryHalt keep reduce-only
  // available only while a live quote exists.
  const lifecyclePhase = target?.phase?.trim().toLowerCase() ?? "";
  const contractMatchesSelection =
    contract !== null &&
    (row
      ? contract.contractId === row.contract
      : target?.options_contract == null ||
        contract.contractId === target.options_contract);
  const matchedContract = contractMatchesSelection ? contract : null;
  const tradingStatusCandidates = [
    row?.tradingStatus,
    target?.tradingStatus,
    matchedContract?.tradingStatus,
  ]
    .map((value) => value?.trim() ?? "")
    .filter((value) => value.length > 0);
  const tradingStatus =
    tradingStatusCandidates.find(
      (value) => value.toUpperCase() !== "TRADING",
    ) ??
    tradingStatusCandidates[0] ??
    "";
  const lifecycleTiming = {
    expiryTs:
      row?.expiryTs ??
      target?.options_expiry_ts ??
      matchedContract?.expiryTs ??
      null,
    lastTradeTs:
      row?.lastTradeTs ??
      target?.lastTradeTs ??
      matchedContract?.lastTradeTs ??
      null,
    cutoffTime:
      row?.cutoffTime ??
      target?.cutoffTime ??
      matchedContract?.cutoffTime ??
      null,
    now,
  };
  const status = stricterOptionStatus(
    resolveOptionLifecycle({
      phase: lifecyclePhase,
      contractStatus: matchedContract?.status,
      tradingStatus: matchedContract?.tradingStatus,
      ...lifecycleTiming,
    }),
    resolveOptionLifecycle({
      phase: lifecyclePhase,
      contractStatus: row?.status ?? target?.status,
      tradingStatus: row?.tradingStatus ?? target?.tradingStatus,
      ...lifecycleTiming,
    }),
  );
  const statusLabel = optionStatusLabel(status);
  const statusTone = optionStatusTone(status);
  const tradingStatusLabel = optionTradingStatusLabel(tradingStatus);
  const lifecycleNotice = lifecycleBlockingNotice(status);
  const reductionAllowed = optionStatusAllowsReduction(status);
  const entryDisabled = !reductionAllowed;
  const canAddMargin =
    target !== null && (status === "trading" || status === "close_only");
  const marginDisabledReason = canAddMargin
    ? undefined
    : `Margin changes unavailable — contract is ${statusLabel}`;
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
      // A pending/halted or otherwise closed contract does not seed a live
      // price into the disabled ticket (#64b).
      setPrice(
        entryDisabled
          ? ""
          : snapToTick(seed?.price || row?.mark || row?.last || "", contract.priceTick),
      );
      setVolume(String(Math.max(minOrder || 1, 1)));
      setLeverage(Math.min(5, maxLeverage));
      setReduceOnly(false);
      setResult(null);
      setSeedNote(null);
    }
  }, [contract, seed, row, minOrder, maxLeverage, entryDisabled]);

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
    if (!canAddMargin) {
      setShowMargin(false);
      return;
    }
    setShowMargin(true);
    setResult(null);
  }, [marginSeed?.nonce, canAddMargin]);

  useEffect(() => {
    if (!canAddMargin) setShowMargin(false);
  }, [canAddMargin]);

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

  const requestQuote = () => {
    if (!target || !contract) {
      return Promise.reject(new Error("no options contract"));
    }
    return getOptionMarginQuote({
      target: target.id,
      userId,
      side,
      price: snappedPrice,
      volume,
      reduceOnly,
      marginMode,
      leverage,
    });
  };

  // Debounced ledger margin quote. The quote also fixes the risk epoch the
  // order must present, so a stale mark cannot silently place at new margin.
  useEffect(() => {
    quoteGeneration.current += 1;
    const generation = quoteGeneration.current;
    setQuote(null);
    setQuoteFetchedAt(null);
    setQuoteError(null);
    if (!target || !contract || userId < 0) {
      setQuoting(false);
      return;
    }
    if (!reduceOnly && !allowedRisk(status)) {
      setQuoteError(`contract ${statusLabel} is not accepting new risk`);
      setQuoting(false);
      return;
    }
    if (reduceOnly && !reductionAllowed) {
      setQuoteError(`contract ${statusLabel} cannot be reduced during settlement`);
      setQuoting(false);
      return;
    }
    if (!validShape) {
      setQuoting(false);
      return;
    }
    const timer = setTimeout(() => {
      setQuoting(true);
      requestQuote()
        .then((next) => {
          if (generation !== quoteGeneration.current) return;
          setQuote(next);
          setQuoteFetchedAt(Date.now());
          setQuoteNow(Date.now());
          setQuoteError(null);
        })
        .catch((error) => {
          if (generation !== quoteGeneration.current) return;
          setQuote(null);
          setQuoteFetchedAt(null);
          setQuoteError(humanizeDeskError(error));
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
    statusLabel,
    reductionAllowed,
  ]);

  const hasQuote = quote !== null;
  // Keep a long-open ticket's quote fresh in the background; submitting still
  // retries once with a fresh quote if the epoch window is exceeded.
  useEffect(() => {
    if (!hasQuote || !target || !contract || !validShape || userId < 0) return;
    if (!reduceOnly && !allowedRisk(status)) return;
    if (reduceOnly && !reductionAllowed) return;
    const generation = quoteGeneration.current;
    const timer = setInterval(() => {
      requestQuote()
        .then((next) => {
          if (generation !== quoteGeneration.current) return;
          setQuote(next);
          setQuoteFetchedAt(Date.now());
          setQuoteNow(Date.now());
          setQuoteError(null);
        })
        .catch(() => {
          // Keep the current quote visible; submit refreshes on stale_risk.
        });
    }, QUOTE_REFRESH_MS);
    return () => clearInterval(timer);
  }, [
    hasQuote,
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
    reductionAllowed,
  ]);

  // Tick the displayed quote age while a quote is on screen.
  useEffect(() => {
    if (!quote) return;
    setQuoteNow(Date.now());
    const timer = setInterval(() => setQuoteNow(Date.now()), 500);
    return () => clearInterval(timer);
  }, [quote]);

  const submitBlocked = useMemo(() => {
    if (!target) return "no options target";
    if (!contract) return "no contract selected";
    if (reduceOnly && !reductionAllowed) {
      return `contract is ${statusLabel}; reduce-only is unavailable`;
    }
    if (!allowedRisk(status) && !reduceOnly) {
      return `contract is ${statusLabel}; new risk is unavailable`;
    }
    if (!validShape) return "enter a valid price and contract quantity";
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
    statusLabel,
    reductionAllowed,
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
    if (!quote) return;
    setSubmitting(true);
    setResult(null);
    try {
      const { result: response, retried } = await placeWithStaleRiskRetry({
        quote,
        place: (activeQuote) =>
          placeOptionOrder({
            user_id: userId,
            symbol: target.id,
            side,
            price: snappedPrice,
            volume,
            reduce_only: reduceOnly,
            margin_mode: marginMode,
            leverage,
            // Reduce-only orders add no risk and paid-in-full buys do not
            // depend on the checkpoint epoch; shorts present the quoted epoch,
            // which the ledger accepts inside a bounded refresh window.
            expected_risk_epoch: reduceOnly ? 0 : activeQuote.risk_epoch,
            // The ledger caps only the opening short's initial margin; a
            // buy's initial_margin field is the full notional while
            // required_hold is just premium + fee. Sending required_hold for
            // a buy rejects it as quote_exceeded.
            max_initial_margin:
              side === "Sell" && !reduceOnly ? activeQuote.required_hold : undefined,
            client_order_id: newOptionClientId(),
            tif,
            post_only: postOnly,
            wait_ms: 0,
          }),
        requote: async () => {
          const fresh = await requestQuote();
          return fresh;
        },
        onQuote: (fresh) => {
          setQuote(fresh);
          setQuoteFetchedAt(Date.now());
          setQuoteNow(Date.now());
          setQuoteError(null);
        },
      });
      let finalState = response.state;
      let engineSequence = response.engine_sequence;
      const orderId = response.order_id || response.intent_id;
      // Refresh the ledger-wide overview as soon as the ledger accepts the
      // order so the account/margin record appears without waiting for the
      // intent bind (and again after the terminal state below).
      onPlaced();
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
      const detail =
        engineSequence !== null && engineSequence !== undefined
          ? `engine sequence ${engineSequence}`
          : response.message;
      const nextResult = {
        ok: !rejected,
        title: `${orderStateLabel(finalState)} · ${orderId}`,
        text: retried ? `${detail} · ${STALE_RISK_RETRIED_COPY}` : detail,
        orderId,
      };
      setResult(nextResult);
      // Successful submissions/fills are notified by the page's overview
      // watcher (one fill notification per order). Only a rejection resolved
      // here is emitted, coalesced by the store with any overview rejection.
      if (rejected) {
        notify(
          {
            kind: "rejected",
            tone: "bad",
            title: "Options order rejected",
            message: `${side} ${volume} ${right.toUpperCase()} ${displaySymbol} · ${orderStateLabel(finalState)}`,
            symbol: displaySymbol,
            orderId,
            clientOrderId: orderId,
            side,
            price: snappedPrice,
            qty: volume,
          },
          { userId, account: "options" },
        );
      }
      setSeedNote(null);
      onPlaced();
    } catch (error) {
      const message = humanizeDeskError(error);
      setResult({
        ok: false,
        title: "Order rejected",
        text: message,
      });
      notify(
        {
          kind: "rejected",
          tone: "bad",
          title: "Options order rejected",
          message: `${displaySymbol} · ${message}`,
          symbol: displaySymbol,
        },
        { userId, account: "options" },
      );
    } finally {
      setSubmitting(false);
    }
  };

  const fillFraction = (fraction: number) => {
    if (!quote) return;
    const max = Number(quote.max_contracts);
    if (!Number.isFinite(max) || max <= 0) return;
    const next = Math.floor(max * fraction);
    if (next > 0) setVolume(String(next));
  };
  const fillMax = () => fillFraction(1);

  // Reflect later private overview updates (fill/cancel/expire) in the ticket
  // banner for the order it submitted (TERM-206).
  useEffect(() => {
    if (!result?.orderId) return;
    const row = orders.find((order) => String(order.order.id) === result.orderId);
    if (!row) return;
    const label = orderStateLabel(row.order.state);
    setResult((current) => {
      if (!current || current.orderId !== result.orderId) return current;
      if (current.title.startsWith(label)) return current;
      return {
        ...current,
        ok: !["Rejected", "Cancelled", "Expired"].includes(label),
        title: `${label} · ${current.orderId}`,
        text:
          row.order.engine_sequence != null
            ? `engine sequence ${row.order.engine_sequence}`
            : current.text,
      };
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [orders, result?.orderId]);

  useEffect(() => {
    const onSide = (event: Event) => {
      const side = (event as CustomEvent<string>).detail;
      if (side === "Buy" || side === "Sell") setSide(side);
    };
    window.addEventListener("terminal:side", onSide);
    return () => window.removeEventListener("terminal:side", onSide);
  }, []);

  const maxContracts = quote ? Number(quote.max_contracts) : null;
  const health = Number(risk?.health ?? 0);
  const healthTone = health <= 0 ? "" : health < 1.1 ? "sell" : health < 1.3 ? "warn" : "buy";

  if (blockedNotice && !target) {
    return (
      <aside className={`panel options-ticket ${sheetOpen ? "sheet-open" : ""}`}>
        <div className="option-stale" role="alert" data-options-selection="unavailable">
          {blockedNotice}
        </div>
      </aside>
    );
  }
  if (!target && !contract && !row) {
    return (
      <aside className={`panel options-ticket ${sheetOpen ? "sheet-open" : ""}`}>
        <div className="option-stale" role="status" data-options-selection="cleared">
          No contract selected. Choose a strike or position from the chain to trade.
        </div>
      </aside>
    );
  }

  return (
    <aside
      className={`panel options-ticket ${sheetOpen ? "sheet-open" : ""}`}
      data-option-trading-status={tradingStatus ? tradingStatus.toUpperCase() : undefined}
      data-option-lifecycle={status}
    >
      <div className="option-contract-head">
        <div>
          <div className="option-contract-title">
            <strong className="mono">{row?.symbol ?? contract?.symbol ?? "Select a contract"}</strong>
            <span className={`badge ${right === "call" ? "buy" : "sell"}`}>
              {right.toUpperCase()}
            </span>
          </div>
          <div className="muted small option-contract-meta">
            <span>
              {contract
                ? `strike ${formatSymbolPrice(contract.strike, display)} · ${new Date(contract.expiryTs).toISOString().slice(0, 10)} · ×${contract.multiplier}`
                : "click a chain row to select"}
            </span>
            <span className={`badge ${statusTone}`} data-option-status={status}>
              {statusLabel}
            </span>
            {tradingStatus && tradingStatus.toUpperCase() !== "TRADING" ? (
              <span
                className={`badge ${statusTone}`}
                data-option-trading-status={tradingStatus.toUpperCase()}
              >
                {tradingStatusLabel}
              </span>
            ) : null}
          </div>
        </div>
        {onSheetClose ? (
          <div className="option-contract-actions">
            <button
              type="button"
              className={`options-sheet-close ${sheetOpen ? "visible" : ""}`}
              onClick={onSheetClose}
              aria-label="Close trade panel"
            >
              ✕
            </button>
          </div>
        ) : null}
      </div>

      <div className="option-mark-strip">
        <div>
          <span className="muted small">Mark</span>
          <strong className="mono">{mark ? formatSymbolPrice(mark.markPrice, display) : row ? formatSymbolPrice(row.mark, display) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">Last</span>
          <strong className="mono">{row ? formatSymbolPrice(row.last, display) : "—"}</strong>
        </div>
        <div>
          <span className="muted small">IV</span>
          <strong className="mono">
            {mark
              ? ivLabel(mark.markIV, mark.delta)
              : row
                ? ivLabel(row.iv, row.greeks.delta)
                : "—"}
          </strong>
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
      {lifecycleNotice ? (
        <div className="option-stale" role="status" data-options-lifecycle={status}>
          {lifecycleNotice}
        </div>
      ) : null}

      <div className="ticket-account">
        <span className="muted small">user {userId}</span>
        <span className="muted small">Options · USD collateral</span>
      </div>

      <form className="option-ticket-form" onSubmit={submit}>
        <div className="side-tabs">
          <button
            type="button"
            className={`side-tab buy ${side === "Buy" ? "active" : ""}`}
            disabled={entryDisabled}
            onClick={() => setSide("Buy")}
          >
            Buy
          </button>
          <button
            type="button"
            className={`side-tab sell ${side === "Sell" ? "active" : ""}`}
            disabled={entryDisabled}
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
            disabled={entryDisabled}
            onChange={(event) => setPrice(event.target.value)}
            onBlur={() => setPrice(snapToTick(price, priceTick))}
          />
          <span className="line-unit">USD</span>
        </label>

        <div className="options-quick-prices">
          <button type="button" disabled={entryDisabled || !row || Number(row.bid) <= 0} onClick={() => setPrice(snapToTick(row?.bid ?? "", priceTick))}>
            Bid
          </button>
          <button type="button" disabled={entryDisabled || !row || Number(row.mark) <= 0} onClick={() => setPrice(snapToTick(row?.mark ?? "", priceTick))}>
            Mark
          </button>
          <button type="button" disabled={entryDisabled || !row || Number(row.ask) <= 0} onClick={() => setPrice(snapToTick(row?.ask ?? "", priceTick))}>
            Ask
          </button>
        </div>

        <label className="line-field">
          <span className="line-label">Contracts</span>
          <input
            value={volume}
            inputMode="decimal"
            placeholder={contract?.qtyStep ?? "1"}
            disabled={entryDisabled}
            onChange={(event) => setVolume(event.target.value)}
          />
          <span className="line-unit">
            <button type="button" className="max-button" disabled={entryDisabled || !quote || maxContracts === null} onClick={fillMax}>
              Max
            </button>
          </span>
        </label>
        <div className="quick-percent" role="group" aria-label="Contract quantity percentage">
          {[0.25, 0.5, 0.75, 1].map((fraction) => (
            <button
              key={fraction}
              type="button"
              disabled={entryDisabled || !quote || maxContracts === null || maxContracts <= 0}
              onClick={() => fillFraction(fraction)}
            >
              {fraction * 100}%
            </button>
          ))}
        </div>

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
            <button
              type="button"
              className="ghost"
              disabled={!canAddMargin}
              title={marginDisabledReason}
              onClick={() => setShowMargin((value) => !value)}
            >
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
            availableExact={state?.account?.available ?? null}
            spotBalance={spotBalance}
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
                disabled={entryDisabled}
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
                disabled={entryDisabled}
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
              disabled={entryDisabled}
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
            <input type="checkbox" checked={reduceOnly} disabled={entryDisabled} onChange={(event) => setReduceOnly(event.target.checked)} />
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
                  <strong className="mono">{leverageLabel(quote.effective_leverage)}</strong>
                </div>
              </>
            ) : null}
            <div>
              <span className="muted small">Max contracts</span>
              <strong className="mono">{formatSymbolQuantity(quote.max_contracts, display)}</strong>
            </div>
            <div>
              <span className="muted small">Risk epoch</span>
              <strong className="mono">{quote.risk_epoch}</strong>
            </div>
            <div>
              <span className="muted small">Quote age</span>
              <strong
                className={`mono ${
                  quoteFetchedAt !== null &&
                  quoteAgeMs(quoteFetchedAt, quoteNow) > QUOTE_STALE_AGE_MS
                    ? "warn"
                    : ""
                }`}
              >
                {quoteFetchedAt === null
                  ? "—"
                  : formatQuoteAge(quoteAgeMs(quoteFetchedAt, quoteNow))}
              </strong>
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
        <div className={`result-banner ${result.ok ? "good" : "bad"}`} role="status" aria-live="polite">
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
  availableExact = null,
  spotBalance,
  directionLabel,
  maxLeverage,
  onUseLeverage,
  onClose,
  onDone,
}: {
  target: DeskTarget | null;
  userId: number;
  available: number;
  availableExact?: string | null;
  spotBalance?: string | null;
  directionLabel: OptionSide;
  maxLeverage: number;
  onUseLeverage: (leverage: number) => void;
  onClose: () => void;
  onDone: () => void;
}) {
  const { notifyTransferResult } = useNotifications();
  const [direction, setDirection] = useState<"deposit" | "withdraw">("deposit");
  const [amount, setAmount] = useState("1000");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<OptionCollateralResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [leverSet, setLeverSet] = useState<number | null>(null);
  const sourceBalance =
    direction === "deposit"
      ? spotBalance ?? "0"
      : availableExact ?? String(available);
  const sourceLabel = direction === "deposit" ? "Spot" : "Options";
  const maxAmount = floorMaxAmount(sourceBalance, 2);
  const validation = validateTransferAmount(amount, sourceBalance, "USD", 2);
  const leverChoices = [1, 2, 5, 8].filter((value) => value <= Math.max(1, maxLeverage));

  useEffect(() => {
    setResult(null);
    setError(null);
  }, [target?.id]);

  const submit = async () => {
    if (!target) {
      setError("no options target");
      return;
    }
    if (!validation.valid || !validation.normalized) {
      setError(validation.error ?? "Enter a valid amount.");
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
        amount: validation.normalized,
        clientTransferId: newOptionClientId(),
      });
      setResult(next);
      setError(null);
      notifyTransferResult(
        {
          transfer_id: next.transfer_id,
          state: next.state,
          amount: validation.normalized,
          route: direction === "deposit" ? ["spot", "options"] : ["options", "spot"],
        },
        { userId, account: "options" },
        "USD",
      );
      // The bridge worker usually completes in under a second; refresh the
      // account/portfolio a moment later so the Transactions tab catches up.
      window.setTimeout(onDone, 1_200);
    } catch (submitError) {
      setError(friendlyTransferError(submitError));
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
          onClick={() => {
            setDirection("deposit");
            setError(null);
            setResult(null);
          }}
        >
          Deposit
        </button>
        <button
          type="button"
          className={direction === "withdraw" ? "active" : ""}
          onClick={() => {
            setDirection("withdraw");
            setError(null);
            setResult(null);
          }}
        >
          Withdraw
        </button>
      </div>
      <label className="line-field">
        <span className="line-label">Amount</span>
        <input
          value={amount}
          inputMode="decimal"
          aria-label="Margin transfer amount"
          onChange={(event) => {
            setAmount(event.target.value);
            setError(null);
          }}
          placeholder="1000"
        />
        <span className="line-unit">USD</span>
      </label>
      <div className="quick-percent" role="group" aria-label="Margin amount percentage">
        {[0.25, 0.5, 0.75, 1].map((fraction) => (
          <button
            key={fraction}
            type="button"
            disabled={maxAmount === "0"}
            onClick={() => {
              const next = floorDecimal(String(Number(maxAmount) * fraction), 2);
              if (next && next !== "0") {
                setAmount(next);
                setError(null);
              }
            }}
          >
            {fraction * 100}%
          </button>
        ))}
      </div>
      <div className="option-margin-meta muted small">
        <span>
          {sourceLabel} available {usd(Number(sourceBalance || 0))} USD
        </span>
        <span>Fee 0 · bridge settlement</span>
      </div>
      {amount.trim() !== "" && !validation.valid ? (
        <div className="muted small" role="status" aria-live="polite">{validation.error}</div>
      ) : null}
      <button
        type="button"
        className={`submit ${direction === "deposit" ? "buy" : "sell"}`}
        disabled={busy || !validation.valid || !target}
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
        <div className="option-margin-result" role="status" aria-live="polite">
          <span className={`badge ${transferStateTone(result.state)}`}>
            {legStateLabel(result.state)}
          </span>
          <span className="mono small">{result.transfer_id}</span>
          <span className="muted small">
            {result.direction === "deposit" ? "Spot → Options" : "Options → Spot"} · the
            Transactions tab follows the bridge.
          </span>
        </div>
      ) : null}
      {error ? <div className="option-quote-placeholder bad" role="alert">{error}</div> : null}
    </div>
  );
}

function normalizeState(value: string): string {
  return value.replace(/[A-Z]/g, (letter) => `_${letter.toLowerCase()}`).replace(/^_/, "");
}
