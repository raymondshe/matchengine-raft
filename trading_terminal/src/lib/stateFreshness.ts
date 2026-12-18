// Order-state freshness rules shared by the desk hook and tests.
//
// State snapshots and private execution reports both carry the engine event
// cursor (`log_index`/`ordinal`). A state snapshot older than the latest
// applied execution report must never overwrite it; optimistic cancel/amend
// overlays stay visible until the authoritative state confirms the outcome.

import { patchDeskConditionals, patchDeskStateOrder } from "./deskPatch";
import type {
  DeskConditionalOrder,
  DeskOrderReport,
  DeskOrderStatus,
  DeskState,
  Side,
} from "./types";

export interface EventCursor {
  log_index: number;
  ordinal: number;
}

export interface PendingAmendOverlay {
  price?: string;
  volume?: string;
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
  snapshotLedgerSeq: number | null = null,
  lastLedgerSeq: number | null = null,
): boolean {
  const staleAgainst = (known: EventCursor | null) => {
    if (!known) return false;
    if (!snapshot) return true;
    return compareEventCursors(known, snapshot) > 0;
  };
  if (staleAgainst(lastReport) || staleAgainst(lastState)) return true;
  if (lastLedgerSeq !== null) {
    if (snapshotLedgerSeq === null || snapshotLedgerSeq < lastLedgerSeq) return true;
  }
  return false;
}

/** Applied perp-ledger sequence carried by a `/state` snapshot, if any. */
export function stateLedgerSeq(state: DeskState): number | null {
  const raw = state.ledgerSeq;
  if (raw === null || raw === undefined) return null;
  const value = Number(raw);
  return Number.isFinite(value) && value >= 0 ? value : null;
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


export interface OrderReportReduction {
  applied: boolean;
  state: DeskState;
  conditionals: DeskConditionalOrder[];
  reportCursor: EventCursor | null;
  nextReportCursor: EventCursor | null;
  clearedCancels: number[];
  clearedAmends: number[];
}

export interface ReportPendingClearance {
  ids: number[];
  clearCancels: boolean;
  clearAmends: boolean;
}

/** Order ids and overlays a private execution report resolves. */
export function reportPendingClearance(report: DeskOrderReport): ReportPendingClearance {
  const ids: number[] = [];
  const sequence = Number(report.i);
  if (Number.isFinite(sequence) && sequence > 0) ids.push(sequence);
  if (report.prev != null) {
    const previous = Number(report.prev);
    if (Number.isFinite(previous) && previous > 0 && !ids.includes(previous)) ids.push(previous);
  }
  const terminalReport =
    ["FILLED", "CANCELED", "CANCELLED", "EXPIRED"].includes(report.X) ||
    ["CANCELED", "CANCELLED", "EXPIRED"].includes(report.x);
  const amendReport = report.x === "REPLACED" || report.x === "AMENDMENT";
  return {
    ids,
    clearCancels: terminalReport,
    clearAmends: terminalReport || amendReport,
  };
}

/** Apply one normalized private execution report with a cursor guard. */
export function reduceOrderReport(
  current: { state: DeskState; conditionals: DeskConditionalOrder[] },
  report: DeskOrderReport,
  lastReportCursor: EventCursor | null,
  lastStateCursor: EventCursor | null,
): OrderReportReduction {
  const reportCursor = reportEventCursor(report);
  const known = maxEventCursor(lastReportCursor, lastStateCursor);
  if (reportCursor && known && compareEventCursors(reportCursor, known) < 0) {
    return {
      applied: false,
      state: current.state,
      conditionals: current.conditionals,
      reportCursor,
      nextReportCursor: lastReportCursor,
      clearedCancels: [],
      clearedAmends: [],
    };
  }
  const clearance = reportPendingClearance(report);
  const conditionals = patchDeskConditionals(current.conditionals, report);
  const patched = patchDeskStateOrder(current.state, report);
  const state =
    conditionals !== current.conditionals && patched.perp
      ? { ...patched, perp: { ...patched.perp, conditionals } }
      : patched;
  return {
    applied: true,
    state,
    conditionals,
    reportCursor,
    nextReportCursor: maxEventCursor(lastReportCursor, reportCursor),
    clearedCancels: clearance.clearCancels ? clearance.ids : [],
    clearedAmends: clearance.clearAmends ? clearance.ids : [],
  };
}

export interface ConditionalOverlayResult {
  conditionals: DeskConditionalOrder[];
  optimisticConditionalKeys: Set<string>;
}

/**
 * Keep optimistic `cancel_pending` overlays (including both OCO legs) until
 * the server snapshot marks the conditional terminal or drops it.
 */
export function applyOptimisticConditionals(
  conditionals: DeskConditionalOrder[],
  optimisticKeys: Set<string>,
  prefix: string,
): ConditionalOverlayResult {
  const next = new Set(optimisticKeys);
  const merged = conditionals.map((entry) => {
    const key = `${prefix}${entry.id}`;
    if (!next.has(key)) return entry;
    if (isConditionalTerminal(entry.state)) {
      next.delete(key);
      return entry;
    }
    return { ...entry, state: "cancel_pending" as const };
  });
  const serverIds = new Set(conditionals.map((entry) => `${prefix}${entry.id}`));
  for (const key of [...next]) {
    if (key.startsWith(prefix) && !serverIds.has(key)) next.delete(key);
  }
  return { conditionals: merged, optimisticConditionalKeys: next };
}

/** Drop pending cancel overlays confirmed by the snapshot (order gone). */
export function clearResolvedPendingCancels(
  pending: Record<string, true>,
  prefix: string,
  state: DeskState,
): Record<string, true> {
  let changed = false;
  const next = { ...pending };
  for (const mapKey of Object.keys(next)) {
    if (!mapKey.startsWith(prefix)) continue;
    const sequence = Number(mapKey.slice(prefix.length));
    if (!hasOrderSequence(state, sequence)) {
      delete next[mapKey];
      changed = true;
    }
  }
  return changed ? next : pending;
}

/** Drop pending amend overlays confirmed by the snapshot terms or a reprice. */
export function clearResolvedPendingAmends(
  pending: Record<string, PendingAmendOverlay>,
  prefix: string,
  state: DeskState,
): Record<string, PendingAmendOverlay> {
  let changed = false;
  const next = { ...pending };
  for (const mapKey of Object.keys(next)) {
    if (!mapKey.startsWith(prefix)) continue;
    const sequence = Number(mapKey.slice(prefix.length));
    const overlay = next[mapKey];
    const entry = findOrderEntry(state, sequence);
    if (!entry) {
      delete next[mapKey];
      changed = true;
      continue;
    }
    const priceMatches = !overlay?.price || sameDecimal(entry.order.price, overlay.price);
    const volumeMatches = !overlay?.volume || sameDecimal(entry.order.volume, overlay.volume);
    if (priceMatches && volumeMatches && (overlay?.price || overlay?.volume)) {
      delete next[mapKey];
      changed = true;
    }
  }
  return changed ? next : pending;
}

export interface SnapshotApplyInput {
  key: string;
  next: DeskState;
  lastReportCursor: EventCursor | null;
  lastStateCursor: EventCursor | null;
  lastLedgerSeq: number | null;
  pendingCancels: Record<string, true>;
  pendingAmends: Record<string, PendingAmendOverlay>;
  optimisticConditionalKeys: Set<string>;
}

export type SnapshotApplyResult =
  | { applied: false }
  | {
      applied: true;
      state: DeskState;
      conditionals: DeskConditionalOrder[];
      stateCursor: EventCursor | null;
      ledgerSeq: number | null;
      pendingCancels: Record<string, true>;
      pendingAmends: Record<string, PendingAmendOverlay>;
      optimisticConditionalKeys: Set<string>;
    };

/**
 * Decide whether a `/state` snapshot may replace the current desk view. A
 * snapshot older than the latest private report, the last applied state
 * cursor, or the latest perp ledger sequence is rejected.
 */
export function applyStateSnapshot(input: SnapshotApplyInput): SnapshotApplyResult {
  const snapshotCursor = stateSnapshotCursor(input.next);
  const snapshotLedgerSeq = stateLedgerSeq(input.next);
  if (
    isStaleStateSnapshot(
      snapshotCursor,
      input.lastReportCursor,
      input.lastStateCursor,
      snapshotLedgerSeq,
      input.lastLedgerSeq,
    )
  ) {
    return { applied: false };
  }
  const stateCursor = snapshotCursor
    ? maxEventCursor(input.lastStateCursor, snapshotCursor)
    : input.lastStateCursor;
  const ledgerSeq =
    snapshotLedgerSeq !== null
      ? Math.max(input.lastLedgerSeq ?? 0, snapshotLedgerSeq)
      : input.lastLedgerSeq;
  let conditionals = input.next.perp?.conditionals ?? [];
  let optimisticConditionalKeys = input.optimisticConditionalKeys;
  if (input.next.perp && optimisticConditionalKeys.size > 0) {
    const overlay = applyOptimisticConditionals(
      conditionals,
      optimisticConditionalKeys,
      `${input.key}:`,
    );
    conditionals = overlay.conditionals;
    optimisticConditionalKeys = overlay.optimisticConditionalKeys;
  }
  const mergedState =
    input.next.perp && conditionals !== input.next.perp.conditionals
      ? { ...input.next, perp: { ...input.next.perp, conditionals } }
      : input.next;
  const prefix = `${input.key}:`;
  const pendingCancels = clearResolvedPendingCancels(input.pendingCancels, prefix, mergedState);
  const pendingAmends = clearResolvedPendingAmends(input.pendingAmends, prefix, mergedState);
  return {
    applied: true,
    state: mergedState,
    conditionals,
    stateCursor,
    ledgerSeq,
    pendingCancels,
    pendingAmends,
    optimisticConditionalKeys,
  };
}

/** OCO pair keys to drop once both legs reach a terminal conditional state. */
export function ocoPairsToRemove(
  conditionals: DeskConditionalOrder[],
  ocoPairs: Record<string, string>,
  prefix: string,
): string[] {
  const byId = new Map(conditionals.map((entry) => [entry.id, entry]));
  const removals = new Set<string>();
  for (const [key, partnerId] of Object.entries(ocoPairs)) {
    if (!key.startsWith(prefix)) continue;
    const id = key.slice(prefix.length);
    const left = byId.get(id);
    const right = byId.get(partnerId);
    if (!left || !right) continue;
    if (isConditionalTerminal(left.state) && isConditionalTerminal(right.state)) {
      removals.add(key);
      removals.add(`${prefix}${partnerId}`);
    }
  }
  return [...removals];
}

export interface RetryFreshOptions {
  attempts?: number;
  baseMs?: number;
  maxMs?: number;
  sleep?: (ms: number) => Promise<void>;
}

/** Retry fresh state reads until `predicate` observes the expected outcome. */
export async function retryFreshState(
  key: string,
  currentKey: () => string,
  refresh: () => Promise<void>,
  read: () => { key: string; state: DeskState } | null,
  predicate: (state: DeskState) => boolean,
  options: RetryFreshOptions = {},
): Promise<boolean> {
  const attempts = options.attempts ?? 12;
  const baseMs = options.baseMs ?? 120;
  const maxMs = options.maxMs ?? 1_000;
  const sleep =
    options.sleep ??
    ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));
  for (let attempt = 0; attempt < attempts; attempt += 1) {
    if (currentKey() !== key) return false;
    await refresh();
    if (currentKey() !== key) return false;
    const current = read();
    if (current?.key === key && predicate(current.state)) return true;
    const delayMs = Math.min(maxMs, baseMs * (attempt + 1));
    await sleep(delayMs);
  }
  const current = read();
  return Boolean(current?.key === key && predicate(current.state));
}
