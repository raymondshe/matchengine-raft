// Options lifecycle and historical-contract helpers.
//
// Rotated/expired option contracts disappear from the live chain, but their
// ledger positions and settlements still carry the full contract spec in
// `OptionPositionView.contract`. Resolve the label/terms from that payload
// (and the BFF target catalog when still present), derive the lifecycle state
// and decide which row actions remain valid.

import type { OptionChainRow, OptionPositionView } from "./options";
import type { DeskTarget } from "./types";

export type OptionLifecycleStatus =
  | "trading"
  | "close_only"
  | "listed"
  | "draft"
  | "expiry_halt"
  | "settling"
  | "settled"
  | "expired"
  | "delisted"
  | "unavailable"
  | "unknown";

export type OptionStatusTone = "good" | "warn" | "bad" | "neutral";

export interface HistoricalOptionContract {
  contract: number;
  symbol: string;
  expiryTs: number;
  strike: string;
  right: "call" | "put";
  multiplier: string;
  priceTick: string;
  qtyStep: string;
  rawStatus: string;
  status: OptionLifecycleStatus;
  target: number | null;
  settlementTs: number | null;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object"
    ? (value as Record<string, unknown>)
    : null;
}

function positiveNumber(value: unknown): number {
  const parsed = Number(value);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : 0;
}

export function underlyingOptionCode(value: string | null | undefined): string {
  const compact = (value ?? "").toUpperCase().replace(/[^A-Z0-9]/g, "");
  for (const suffix of ["USDT", "USDC", "USD"]) {
    if (compact.length > suffix.length && compact.endsWith(suffix)) {
      return compact.slice(0, -suffix.length);
    }
  }
  return compact;
}

export function yymmddUtc(ts: number): string {
  const date = new Date(ts);
  if (!Number.isFinite(ts) || ts <= 0 || Number.isNaN(date.getTime())) return "";
  return `${String(date.getUTCFullYear() % 100).padStart(2, "0")}${String(
    date.getUTCMonth() + 1,
  ).padStart(2, "0")}${String(date.getUTCDate()).padStart(2, "0")}`;
}

export function normalizeOptionStrike(value: unknown): string {
  if (value === null || value === undefined) return "";
  const text = String(value).trim();
  if (!text) return "";
  if (!text.includes(".")) return text;
  return text.replace(/0+$/, "").replace(/\.$/, "");
}

export function normalizeOptionRight(
  value: unknown,
): "call" | "put" | null {
  const normalized = String(value ?? "").trim().toLowerCase();
  if (!normalized) return null;
  if (
    normalized === "call" ||
    normalized === "c" ||
    normalized === "buy"
  ) {
    return "call";
  }
  if (
    normalized === "put" ||
    normalized === "p" ||
    normalized === "sell"
  ) {
    return "put";
  }
  return null;
}

export function optionSymbolFromTerms(
  underlying: string | null | undefined,
  expiryTs: number,
  strike: string,
  right: "call" | "put",
): string {
  const base = underlyingOptionCode(underlying);
  const expiry = yymmddUtc(expiryTs);
  const strikeText = normalizeOptionStrike(strike);
  if (!base || !expiry || !strikeText) return "";
  return `${base}-${expiry}-${strikeText}-${right === "put" ? "P" : "C"}`;
}

export function normalizeOptionStatus(
  value: string | null | undefined,
): OptionLifecycleStatus {
  const normalized = (value ?? "")
    .trim()
    .toLowerCase()
    .replace(/[\s-]+/g, "_");
  switch (normalized) {
    case "trading":
    case "ready":
    case "feed_pending":
    case "active":
    case "open":
      return "trading";
    case "closeonly":
    case "close_only":
      return "close_only";
    case "listed":
      return "listed";
    case "draft":
      return "draft";
    case "expiryhalt":
    case "expiry_halt":
    case "halted":
      return "expiry_halt";
    case "settling":
      return "settling";
    case "settled":
      return "settled";
    case "expired":
      return "expired";
    case "delisted":
      return "delisted";
    case "unavailable":
      return "unavailable";
    default:
      return "unknown";
  }
}

const RESTRICTED_TARGET_PHASES = new Set<OptionLifecycleStatus>([
  "close_only",
  "expiry_halt",
  "settling",
  "settled",
  "expired",
  "delisted",
]);

function lifecycleRank(status: OptionLifecycleStatus): number {
  switch (status) {
    case "draft":
      return 0;
    case "listed":
      return 0;
    case "trading":
      return 1;
    case "close_only":
      return 2;
    case "expiry_halt":
    case "expired":
      return 3;
    case "settling":
      return 4;
    case "settled":
      return 5;
    case "delisted":
      return 6;
    default:
      return -1;
  }
}

/**
 * Pick the canonical lifecycle status from the BFF/LiveContract phase and the
 * replicated contract status. The ledger contract status distinguishes
 * `ExpiryHalt` from the calendar-derived `expired` phase; a more advanced
 * LiveContract phase (e.g. Settling/Settled/Delisted) still wins over a stale
 * `Trading`/`Listed`/`ExpiryHalt` status.
 */
export function combineOptionStatus(
  phase: string | null | undefined,
  contractStatus: string | null | undefined,
): OptionLifecycleStatus {
  const target = normalizeOptionStatus(phase);
  const contract = normalizeOptionStatus(contractStatus);
  if (contract === "unknown") return target;
  if (target === "unknown") return contract;
  if (
    RESTRICTED_TARGET_PHASES.has(target) &&
    lifecycleRank(target) > lifecycleRank(contract)
  ) {
    return target;
  }
  return contract;
}

export function optionStatusLabel(status: OptionLifecycleStatus): string {
  switch (status) {
    case "trading":
      return "Trading";
    case "close_only":
      return "CloseOnly";
    case "listed":
      return "Listed";
    case "draft":
      return "Draft";
    case "expiry_halt":
      return "ExpiryHalt";
    case "settling":
      return "Settling";
    case "settled":
      return "Settled";
    case "expired":
      return "Expired";
    case "delisted":
      return "Delisted";
    case "unavailable":
      return "Unavailable";
    default:
      return "Unknown";
  }
}

export function optionStatusTone(status: OptionLifecycleStatus): OptionStatusTone {
  switch (status) {
    case "trading":
      return "good";
    case "listed":
    case "draft":
    case "close_only":
    case "expiry_halt":
    case "settling":
      return "warn";
    case "settled":
    case "expired":
    case "delisted":
      return "neutral";
    default:
      return "bad";
  }
}

/** New-risk entries are legal only while the contract trades (or legacy listed). */
export function optionStatusAllowsNewRisk(status: OptionLifecycleStatus): boolean {
  return status === "trading" || status === "listed";
}

/** Reductions remain legal through close-only/expiry-halt while quotes exist. */
export function optionStatusAllowsReduction(status: OptionLifecycleStatus): boolean {
  return (
    status === "trading" ||
    status === "close_only" ||
    status === "expiry_halt" ||
    status === "listed"
  );
}

export function settlementProgressNote(
  status: OptionLifecycleStatus,
  settlementTs: number | null,
  now: number,
): string | null {
  switch (status) {
    case "expiry_halt":
      return settlementTs !== null && settlementTs > 0 && now >= settlementTs
        ? "Settlement pending — past expected settlement time"
        : "Expiry halted — awaiting settlement";
    case "settling":
      return "Settlement in progress";
    case "expired":
      return settlementTs !== null && settlementTs > 0 && now >= settlementTs
        ? "Expired — settlement pending"
        : "Expired — awaiting settlement";
    case "settled":
    case "delisted":
      return "Settlement complete — see Exercise history";
    default:
      return null;
  }
}

export function lifecycleBlockingNotice(
  status: OptionLifecycleStatus,
): string | null {
  switch (status) {
    case "close_only":
      return "Contract is CloseOnly — new risk is disabled; reduce-only closes remain available.";
    case "expiry_halt":
      return "Contract is ExpiryHalt — new risk is disabled; settlement is pending.";
    case "settling":
      return "Contract is Settling — settlement is in progress; trading is unavailable.";
    case "expired":
      return "Contract is Expired — awaiting settlement; trading is unavailable.";
    case "settled":
    case "delisted":
      return "Contract is settled — settlement is complete; see Exercise history or collateral transfers.";
    default:
      return null;
  }
}

/**
 * Parse historical contract metadata from a ledger/position record.
 * CamelCase aliases are accepted; an explicit `symbol` on retained metadata
 * wins over reconstructing terms.
 */
export function historicalOptionContractRecord(
  value: unknown,
  underlyingHint?: string | null,
  fallbackContract?: number,
): HistoricalOptionContract | null {
  const raw = asRecord(value);
  if (!raw) return null;
  const contract = Math.trunc(
    positiveNumber(raw.contract_id ?? raw.contractId ?? raw.contract) ||
      fallbackContract ||
      0,
  );
  const expiryTs = positiveNumber(raw.expiry_ts ?? raw.expiryTs);
  const strikeRaw = raw.strike ?? raw.strikePrice;
  const strike = normalizeOptionStrike(strikeRaw);
  const right = normalizeOptionRight(raw.right ?? raw.side);
  if (!contract || !expiryTs || !strike || !right) return null;
  const rawStatus = String(raw.status ?? "");
  const settlementTs = Math.trunc(
    positiveNumber(raw.settlement_ts ?? raw.settlementTs),
  );
  const explicitSymbol =
    typeof raw.symbol === "string" ? raw.symbol.trim() : "";
  const symbol =
    explicitSymbol ||
    optionSymbolFromTerms(underlyingHint, expiryTs, strike, right);
  return {
    contract,
    symbol,
    expiryTs,
    strike,
    right,
    multiplier: String(
      raw.contract_multiplier ?? raw.contractMultiplier ?? raw.multiplier ?? "100",
    ),
    priceTick: String(raw.price_tick ?? raw.priceTick ?? ""),
    qtyStep: String(raw.qty_step ?? raw.qtyStep ?? ""),
    rawStatus,
    status: normalizeOptionStatus(rawStatus),
    target: positiveNumber(raw.target) || null,
    settlementTs: settlementTs > 0 ? settlementTs : null,
  };
}

export function historicalOptionContract(
  view: OptionPositionView,
  underlyingHint?: string | null,
): HistoricalOptionContract | null {
  return historicalOptionContractRecord(
    view.contract,
    underlyingHint,
    view.position.contract,
  );
}

export function historicalOptionContracts(
  records: readonly unknown[],
  underlyingHint?: string | null,
): Map<number, HistoricalOptionContract> {
  const map = new Map<number, HistoricalOptionContract>();
  for (const record of records) {
    const info = historicalOptionContractRecord(record, underlyingHint);
    if (info) map.set(info.contract, info);
  }
  return map;
}

export interface ResolvedPositionOption {
  symbol: string;
  status: OptionLifecycleStatus;
  rawStatus: string;
  statusLabel: string;
  statusTone: OptionStatusTone;
  expiryTs: number | null;
  strike: string | null;
  right: "call" | "put" | null;
  settlementNote: string | null;
  closeBlockedReason: string | null;
  marginBlockedReason: string | null;
}

function positiveRaw(value: string | null | undefined): boolean {
  if (value === null || value === undefined || value.trim() === "") return false;
  const parsed = Number(value);
  return Number.isFinite(parsed) && parsed > 0;
}

export function resolvePositionOption(args: {
  view: OptionPositionView;
  chainRow: OptionChainRow | null;
  target: DeskTarget | null;
  underlyingHint?: string | null;
  now: number;
}): ResolvedPositionOption {
  const { view, chainRow, target, now } = args;
  const historical = historicalOptionContract(
    view,
    args.underlyingHint ?? target?.options_underlying,
  );
  const rawContractStatus =
    historical?.rawStatus ??
    String(asRecord(view.contract)?.status ?? "");
  const rawTargetPhase = target?.phase ?? "";
  const status = combineOptionStatus(rawTargetPhase, rawContractStatus);
  const expiryTs =
    chainRow?.expiryTs ?? historical?.expiryTs ?? target?.options_expiry_ts ?? null;
  const strike =
    chainRow?.strike ?? historical?.strike ?? target?.options_strike ?? null;
  const right =
    (chainRow
      ? normalizeOptionRight(chainRow.right)
      : null) ??
    historical?.right ??
    normalizeOptionRight(target?.options_right);
  const symbol =
    chainRow?.symbol?.trim() ||
    target?.options_symbol?.trim() ||
    historical?.symbol ||
    target?.label?.trim() ||
    target?.id ||
    `contract ${view.position.contract}`;
  const statusLabel = optionStatusLabel(status);
  const settlementNote = settlementProgressNote(
    status,
    historical?.settlementTs ?? null,
    now,
  );
  const size = Number(view.position.size);
  const closePrice = chainRow
    ? size >= 0
      ? positiveRaw(chainRow.bid)
        ? chainRow.bid
        : positiveRaw(chainRow.mark)
          ? chainRow.mark
          : positiveRaw(chainRow.last)
            ? chainRow.last
            : ""
      : positiveRaw(chainRow.ask)
        ? chainRow.ask
        : positiveRaw(chainRow.mark)
          ? chainRow.mark
          : positiveRaw(chainRow.last)
            ? chainRow.last
            : ""
    : "";
  const reductionAllowed = optionStatusAllowsReduction(status);
  let closeBlockedReason: string | null = null;
  if (!chainRow) {
    if (status === "settling") {
      closeBlockedReason =
        "Settlement in progress — this position will be settled automatically.";
    } else if (status === "settled" || status === "delisted") {
      closeBlockedReason = "Contract settled — see Exercise history.";
    } else if (status === "expired" || status === "expiry_halt") {
      closeBlockedReason =
        "Settlement pending — this position cannot be closed while the contract is expired.";
    } else if (!target) {
      closeBlockedReason = "Contract is no longer listed on this desk.";
    } else {
      closeBlockedReason = "No live quote for this contract.";
    }
  } else if (!reductionAllowed) {
    closeBlockedReason = `Contract is ${statusLabel} — closing is unavailable.`;
  } else if (!target) {
    closeBlockedReason = "Contract target is unavailable.";
  } else if (!closePrice) {
    closeBlockedReason = "No live quote for this contract.";
  }
  let marginBlockedReason: string | null = null;
  if (status !== "trading") {
    marginBlockedReason = `Contract is ${statusLabel} — adding margin is unavailable.`;
  } else if (!target) {
    marginBlockedReason = "Contract is no longer listed on this desk.";
  }
  return {
    symbol,
    status,
    rawStatus: rawContractStatus,
    statusLabel,
    statusTone: optionStatusTone(status),
    expiryTs,
    strike,
    right,
    settlementNote,
    closeBlockedReason,
    marginBlockedReason,
  };
}
