// Order-state freshness rules shared by the desk hook and tests.
//
// State snapshots and private execution reports both carry the engine event
// cursor (`log_index`/`ordinal`). A state snapshot older than the latest
// applied execution report must never overwrite it; optimistic cancel/amend
// overlays stay visible until the authoritative state confirms the outcome.

import type {
  DeskOrderReport,
  DeskOrderStatus,
  DeskState,
  Side,
} from "./types";

export interface EventCursor {
  log_index: number;
  ordinal: number;
}

export type OrderOpOutcome = "pending" | "resolved" | "rejected";

const TERMINAL_ORDER_STATES = new Set([
  "filled",
  "cancelled",
  "canceled",
  "rejected",
  "expired",
  "unknown",
]);

export function compareEventCursors(a: EventCursor, b: EventCursor): number {
  return a.log_index - b.log_index || a.ordinal - b.ordinal;
}

export function maxEventCursor(
  a?: EventCursor | null,
  b?: EventCursor | null,
): EventCursor | null {
  if (!a) return b ?? null;
  if (!b) return a;
  return compareEventCursors(a, b) >= 0 ? a : b;
}

/** Cursor from a normalized private order report (flat or perp-nested). */
export function reportEventCursor(report: DeskOrderReport): EventCursor | null {
  const logIndex = Number(report.logIndex);
  const ordinal = Number(report.ordinal);
  if (Number.isFinite(logIndex) && logIndex >= 0 && Number.isFinite(ordinal) && ordinal >= 0) {
    return { log_index: logIndex, ordinal };
  }
  const raw = typeof report.eventId === "string" ? report.eventId.trim() : "";
  if (raw) {
    const [left, right] = raw.split(":");
    const parsedLog = Number(left);
    const parsedOrdinal = Number(right ?? "0");
    if (Number.isFinite(parsedLog) && parsedLog >= 0 && Number.isFinite(parsedOrdinal) && parsedOrdinal >= 0) {
      return { log_index: parsedLog, ordinal: parsedOrdinal };
    }
  }
  return null;
}

/** Cursor of an authoritative `/state` snapshot. */
export function stateSnapshotCursor(state: DeskState): EventCursor | null {
  const explicit = state.stateVersion;
  if (explicit && Number.isFinite(Number(explicit.log_index)) && Number.isFinite(Number(explicit.ordinal))) {
    return { log_index: Number(explicit.log_index), ordinal: Number(explicit.ordinal) };
  }
  const legacy = state.events?.last_event_id;
  if (legacy && Number.isFinite(Number(legacy.log_index)) && Number.isFinite(Number(legacy.ordinal))) {
    return { log_index: Number(legacy.log_index), ordinal: Number(legacy.ordinal) };
  }
  return null;
}

/**
 * True when `snapshot` is older than either the latest private report cursor
 * or the last applied state cursor. An unversioned snapshot is treated as the
 * oldest cursor so it can never erase a versioned private patch.
 */
export function isStaleStateSnapshot(
  snapshot: EventCursor | null,
  lastReport: EventCursor | null,
  lastState: EventCursor | null,
): boolean {
  const staleAgainst = (known: EventCursor | null) => {
    if (!known) return false;
    if (!snapshot) return true;
    return compareEventCursors(known, snapshot) > 0;
  };
  return staleAgainst(lastReport) || staleAgainst(lastState);
}

export function isTerminalOrderState(state: string): boolean {
  return TERMINAL_ORDER_STATES.has(state.trim().toLowerCase());
}

export function isConditionalTerminal(state: string): boolean {
  const normalized = state.trim().toLowerCase();
  return normalized === "triggered" || normalized === "cancelled" || normalized === "canceled";
}

/** Normalize a decimal amount string for display-equality checks. */
export function normalizeDecimal(value: string): string {
  const raw = String(value ?? "").trim();
  if (!raw) return "";
  const negative = raw.startsWith("-");
  const unsigned = negative ? raw.slice(1) : raw;
  const [integerPart = "0", fractionPart = ""] = unsigned.split(".");
  const integer = integerPart.replace(/^0+(?=\d)/, "") || "0";
  const fraction = fractionPart.replace(/0+$/, "");
  const normalized = fraction ? `${integer}.${fraction}` : integer;
  return negative && normalized !== "0" ? `-${normalized}` : normalized;
}

export function sameDecimal(left: string, right: string): boolean {
  return normalizeDecimal(left) === normalizeDecimal(right);
}

export function orderEntries(state: DeskState) {
  return [...state.orders.items, ...state.stops.items];
}

export function hasOrderSequence(state: DeskState, sequence: number): boolean {
  return orderEntries(state).some((entry) => entry.order.sequence === sequence);
}

export function findOrderEntry(state: DeskState, sequence: number | null | undefined) {
  if (sequence === null || sequence === undefined) return null;
  return orderEntries(state).find((entry) => entry.order.sequence === sequence) ?? null;
}

export interface ExpectedOrderTerms {
  sequence?: number | null;
  side?: Side | string;
  price?: string | null;
  volume?: string | null;
}

/**
 * Check whether the state contains the expected resting order. Sequence is
 * required when known; price/volume compare as normalized decimals and are
 * skipped when absent or zero (market orders).
 */
export function stateHasExpectedOrder(state: DeskState, expected: ExpectedOrderTerms): boolean {
  const entries = orderEntries(state);
  const candidates =
    expected.sequence === null || expected.sequence === undefined
      ? entries
      : entries.filter((entry) => entry.order.sequence === expected.sequence);
  for (const entry of candidates) {
    if (
      expected.side &&
      entry.order.side.trim().toLowerCase() !== String(expected.side).trim().toLowerCase()
    ) {
      continue;
    }
    const expectedPrice = expected.price ? normalizeDecimal(expected.price) : "";
    if (expectedPrice && expectedPrice !== "0" && !sameDecimal(entry.order.price, expected.price ?? "")) {
      continue;
    }
    const expectedVolume = expected.volume ? normalizeDecimal(expected.volume) : "";
    if (expectedVolume && !sameDecimal(entry.order.volume, expected.volume ?? "")) {
      continue;
    }
    return true;
  }
  return false;
}

/** Result of polling the ledger intent for an async cancel. */
export function cancelStatusOutcome(status: DeskOrderStatus): OrderOpOutcome {
  const state = status.state.trim().toLowerCase();
  if (isTerminalOrderState(state)) return "resolved";
  const cancel = (status.cancel ?? "").trim().toLowerCase();
  if (cancel === "dead" || cancel === "quarantined") return "rejected";
  return "pending";
}

/** Result of polling the ledger intent for an async amend. */
export function amendStatusOutcome(status: DeskOrderStatus): OrderOpOutcome {
  const state = status.state.trim().toLowerCase();
  const amend = (status.amend ?? "").trim().toLowerCase();
  if (amend === "dead" || amend === "quarantined") return "rejected";
  if (isTerminalOrderState(state)) return "resolved";
  if (!status.amend_pending && state !== "pending_amend" && amend !== "pending") {
    return "resolved";
  }
  return "pending";
}
