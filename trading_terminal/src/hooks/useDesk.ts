// Order-desk state: the BFF REST loops from `order_system/web/app.js` ported
// to React. State is event-driven (one fresh read on session start, a write or
// a private-socket reconnect), with versioned snapshots so an older cached
// response can never overwrite a newer executionReport patch.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useMarketFeed } from "./useMarketFeed";
import { useNotifications } from "./useNotifications";
import { usePrivateFeed } from "./usePrivateFeed";
import { notificationSymbolForTarget } from "../lib/notifications";
import * as desk from "../lib/desk";
import {
  patchDeskAccountState,
  patchDeskConditionals,
  patchDeskStateOrder,
} from "../lib/deskPatch";
import {
  intentStatusResolved,
  pendingOrderFromResponse,
  pendingRowKey,
  removePendingOrder,
  type PendingDeskOrder,
} from "../lib/orderTracking";
import {
  amendStatusOutcome,
  cancelStatusOutcome,
  compareEventCursors,
  findOrderEntry,
  hasOrderSequence,
  isConditionalTerminal,
  isStaleStateSnapshot,
  isTerminalOrderState,
  maxEventCursor,
  reportEventCursor,
  sameDecimal,
  stateHasExpectedOrder,
  stateSnapshotCursor,
  type EventCursor,
} from "../lib/stateFreshness";
import {
  SessionRequestGate,
  deskSessionKey,
} from "../lib/session";
import type {
  ConditionalBody,
  DeskAccountUpdate,
  DeskAssets,
  DeskBackends,
  DeskConditionalOrder,
  DeskConditionalResult,
  DeskEvent,
  DeskOrderEntry,
  DeskOrderReport,
  DeskPerpPosition,
  DeskState,
  DeskWalletTransfer,
  DeskWalletTransferResult,
  DeskWriteResult,
  PlaceBody,
} from "../lib/types";

export interface PendingAmendOverlay {
  price?: string;
  volume?: string;
}

export interface DeskSnapshot {
  backends: DeskBackends | null;
  state: DeskState | null;
  assets: DeskAssets | null;
  positions: DeskPerpPosition[] | null;
  transfers: DeskWalletTransfer[];
  conditionals: DeskConditionalOrder[];
  isPerp: boolean;
  events: DeskEvent[];
  cursor: { log_index: number; ordinal: number } | null;
  paused: boolean;
  /** True after repeated state-poll failures; surfaced quietly in the footer. */
  reconnecting: boolean;
  /** The target catalog could not be read and the page has nothing cached. */
  catalogError: string | null;
  warning: string | null;
  /** Optimistic rows for 202 intents waiting on the dispatcher bind. */
  pendingOrders: PendingDeskOrder[];
  /** Rows with an async cancel in flight, shown as "Cancel pending". */
  pendingCancelSequences: Set<number>;
  /** Rows with an async amend in flight, keyed by their current sequence. */
  pendingAmendOrders: Record<number, PendingAmendOverlay>;
  /** Latest normalized private order frame, used to update the live banner. */
  lastOrderReport: DeskOrderReport | null;
  togglePause: () => void;
  resetEvents: () => void;
  /** Refresh the compact phase/revision snapshot immediately (for example
   * after a `target_closed` rejection). */
  refreshPhases: () => Promise<void>;
  place: (body: Omit<PlaceBody, "user_id" | "target">) => Promise<DeskWriteResult>;
  placeConditional: (
    body: Omit<ConditionalBody, "user_id" | "target">,
  ) => Promise<DeskConditionalResult>;
  cancelConditional: (entry: DeskConditionalOrder) => Promise<DeskConditionalOrder>;
  cancelOrder: (entry: DeskOrderEntry) => Promise<DeskWriteResult>;
  amendOrder: (
    entry: DeskOrderEntry,
    newPrice: string | null,
    newVolume: string | null,
  ) => Promise<DeskWriteResult>;
  walletTransfer: (
    direction: "deposit" | "withdraw",
    amount: string,
  ) => Promise<DeskWalletTransferResult>;
}

const STATE_RETRY_INITIAL_MS = 2_000;
const STATE_RETRY_MAX_MS = 30_000;
const INTENT_POLL_MS = 250;
const INTENT_POLL_ATTEMPTS = 120;
const FRESH_RETRY_ATTEMPTS = 12;
const FRESH_RETRY_BASE_MS = 120;
const FRESH_RETRY_MAX_MS = 1_000;

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

interface DeskSessionSnapshot {
  key: string;
  state: DeskState;
  positions: DeskPerpPosition[] | null;
  transfers: DeskWalletTransfer[];
  conditionals: DeskConditionalOrder[];
}

export function useDesk(
  symbol: string | null,
  userId: number,
  enabled = true,
): DeskSnapshot {
  const {
    backends,
    catalogError,
    refreshCatalog,
  } = useMarketFeed();
  const { notify, notifyOrderReport, notifyTransferResult } = useNotifications();
  const [snapshot, setSnapshot] = useState<DeskSessionSnapshot | null>(null);
  const [pendingOrdersRaw, setPendingOrders] = useState<PendingDeskOrder[]>([]);
  const [pendingCancelsRaw, setPendingCancelsRaw] = useState<Record<string, true>>({});
  const [pendingAmendsRaw, setPendingAmendsRaw] = useState<Record<string, PendingAmendOverlay>>({});
  const [lastReport, setLastReport] = useState<{
    key: string;
    report: DeskOrderReport;
  } | null>(null);
  const [paused, setPaused] = useState(false);
  const [warning, setWarning] = useState<string | null>(null);
  const [reconnecting, setReconnecting] = useState(false);
  const stateFailures = useRef(0);
  const stateChainRef = useRef<Promise<void>>(Promise.resolve());
  const stateRef = useRef<{ key: string; state: DeskState } | null>(null);
  const lastReportCursorRef = useRef<Record<string, EventCursor>>({});
  const lastStateCursorRef = useRef<Record<string, EventCursor>>({});
  const optimisticConditionalIdsRef = useRef<Set<string>>(new Set());
  const requestGate = useRef(new SessionRequestGate());
  const stateLoadedKeyRef = useRef("");
  const refreshStateRef = useRef<(options?: { fresh?: boolean }) => Promise<void>>(
    () => Promise.resolve(),
  );
  const connectedKeyRef = useRef<string | null>(null);
  const retryTimer = useRef<number | undefined>(undefined);
  const seenConditionals = useRef(new Map<string, string>());

  const target = useMemo(() => {
    if (!symbol) return "";
    const targets = backends?.targets ?? [];
    const match = targets.find((entry) => entry.id === symbol);
    return match ? match.id : symbol;
  }, [symbol, backends]);
  const activeKey = deskSessionKey(target, userId);
  const activeKeyRef = useRef(activeKey);
  activeKeyRef.current = activeKey;
  const targetRef = useRef(target);
  targetRef.current = target;
  const userIdRef = useRef(userId);
  userIdRef.current = userId;

  const visibleSnapshot = snapshot && snapshot.key === activeKey ? snapshot : null;
  const state = visibleSnapshot?.state ?? null;
  const positions = visibleSnapshot?.positions ?? null;
  const transfers = visibleSnapshot?.transfers ?? [];
  const conditionals = visibleSnapshot?.conditionals ?? [];
  const pendingOrders = pendingOrdersRaw.filter(
    (entry) => entry.target === target && entry.userId === userId,
  );
  const pendingCancelSequences = useMemo(() => {
    const prefix = `${activeKey}:`;
    const rows = new Set<number>();
    for (const key of Object.keys(pendingCancelsRaw)) {
      if (key.startsWith(prefix)) {
        const sequence = Number(key.slice(prefix.length));
        if (Number.isFinite(sequence)) rows.add(sequence);
      }
    }
    return rows;
  }, [pendingCancelsRaw, activeKey]);
  const pendingAmendOrders = useMemo(() => {
    const prefix = `${activeKey}:`;
    const rows: Record<number, PendingAmendOverlay> = {};
    for (const [key, value] of Object.entries(pendingAmendsRaw)) {
      if (key.startsWith(prefix)) {
        const sequence = Number(key.slice(prefix.length));
        if (Number.isFinite(sequence)) rows[sequence] = value;
      }
    }
    return rows;
  }, [pendingAmendsRaw, activeKey]);
  const lastOrderReport =
    lastReport && lastReport.key === activeKey ? lastReport.report : null;

  const isPerp = useMemo(
    () =>
      (backends?.targets ?? []).some(
        (entry) => entry.id === target && entry.product === "perpetual",
      ),
    [backends, target],
  );
  const notificationAccount = isPerp ? "perp" : "spot";
  const targetDisplaySymbol = useMemo(() => {
    const spec = (backends?.targets ?? []).find((entry) => entry.id === target);
    return notificationSymbolForTarget(spec, target);
  }, [backends, target]);

  const clearRetry = useCallback(() => {
    if (retryTimer.current !== undefined) {
      window.clearTimeout(retryTimer.current);
      retryTimer.current = undefined;
    }
  }, []);

  const clearPendingCancel = useCallback((key: string, sequence: number) => {
    const mapKey = `${key}:${sequence}`;
    setPendingCancelsRaw((current) => {
      if (!(mapKey in current)) return current;
      const next = { ...current };
      delete next[mapKey];
      return next;
    });
  }, []);

  const clearPendingAmend = useCallback((key: string, sequence: number) => {
    const mapKey = `${key}:${sequence}`;
    setPendingAmendsRaw((current) => {
      if (!(mapKey in current)) return current;
      const next = { ...current };
      delete next[mapKey];
      return next;
    });
  }, []);

  const markPendingConditional = useCallback(
    (
      key: string,
      id: string,
      nextState: DeskConditionalOrder["state"] | null,
      optimistic: boolean,
    ) => {
      const optimisticKey = `${key}:${id}`;
      if (optimistic) optimisticConditionalIdsRef.current.add(optimisticKey);
      else optimisticConditionalIdsRef.current.delete(optimisticKey);
      setSnapshot((current) => {
        if (!current || current.key !== key) return current;
        const conditionals = current.conditionals.map((entry) =>
          entry.id === id && nextState ? { ...entry, state: nextState } : entry,
        );
        const nextStateObj = current.state.perp
          ? {
              ...current.state,
              perp: { ...current.state.perp, conditionals },
            }
          : current.state;
        stateRef.current = { key, state: nextStateObj };
        return {
          ...current,
          state: nextStateObj,
          conditionals,
        };
      });
    },
    [],
  );

  const applyOrderReport = useCallback(
    (report: DeskOrderReport) => {
      const key = activeKeyRef.current;
      const reportCursor = reportEventCursor(report);
      const knownCursor = maxEventCursor(
        lastReportCursorRef.current[key],
        lastStateCursorRef.current[key],
      );
      if (
        reportCursor &&
        knownCursor &&
        compareEventCursors(reportCursor, knownCursor) < 0
      ) {
        // A delayed older frame must not roll back a newer snapshot/event.
        return;
      }
      if (reportCursor) {
        const nextKnown = maxEventCursor(lastReportCursorRef.current[key], reportCursor);
        if (nextKnown) lastReportCursorRef.current[key] = nextKnown;
      }
      notifyOrderReport(
        report,
        { userId, account: notificationAccount },
        targetDisplaySymbol || undefined,
      );
      setLastReport({ key, report });
      const ids: number[] = [];
      const sequence = Number(report.i);
      if (Number.isFinite(sequence) && sequence > 0) ids.push(sequence);
      if (report.prev != null) {
        const previous = Number(report.prev);
        if (Number.isFinite(previous) && previous > 0 && !ids.includes(previous)) {
          ids.push(previous);
        }
      }
      const terminalReport =
        ["FILLED", "CANCELED", "CANCELLED", "EXPIRED"].includes(report.X) ||
        ["CANCELED", "CANCELLED", "EXPIRED"].includes(report.x);
      const amendReport = report.x === "REPLACED" || report.x === "AMENDMENT";
      if (terminalReport) {
        for (const id of ids) {
          clearPendingCancel(key, id);
          clearPendingAmend(key, id);
        }
      } else if (amendReport) {
        for (const id of ids) clearPendingAmend(key, id);
      }
      setSnapshot((current) => {
        if (!current || current.key !== activeKeyRef.current) return current;
        const conditionals = patchDeskConditionals(current.conditionals, report);
        const patched = patchDeskStateOrder(current.state, report);
        const state =
          conditionals !== current.conditionals && patched.perp
            ? { ...patched, perp: { ...patched.perp, conditionals } }
            : patched;
        if (conditionals === current.conditionals && state === current.state) {
          return current;
        }
        stateRef.current = { key: current.key, state };
        if (conditionals !== current.conditionals) {
          for (const entry of conditionals) {
            if (isConditionalTerminal(entry.state)) {
              optimisticConditionalIdsRef.current.delete(`${current.key}:${entry.id}`);
            }
          }
        }
        return { ...current, state, conditionals };
      });
    },
    [notifyOrderReport, clearPendingCancel, clearPendingAmend, userId, notificationAccount, targetDisplaySymbol],
  );

  // Private-stream ACCOUNT_UPDATE is the live source for perp balance,
  // positions, mark/risk; patching here avoids full state polls on every fill.
  const applyAccountUpdate = useCallback((update: DeskAccountUpdate) => {
    const key = activeKeyRef.current;
    setSnapshot((current) => {
      if (!current || current.key !== key) return current;
      const next = patchDeskAccountState(
        current.state,
        current.positions,
        update,
        userIdRef.current,
      );
      if (next.state === current.state && next.positions === current.positions) {
        return current;
      }
      stateRef.current = { key, state: next.state };
      return { ...current, state: next.state, positions: next.positions };
    });
  }, []);

  const privateFeed = usePrivateFeed(
    target,
    userId,
    enabled && Boolean(target),
    paused,
    { onOrder: applyOrderReport, onAccount: applyAccountUpdate },
  );

  const applyState = useCallback(
    (key: string, next: DeskState): boolean => {
      const snapshotCursor = stateSnapshotCursor(next);
      const reportCursor = lastReportCursorRef.current[key] ?? null;
      const stateCursor = lastStateCursorRef.current[key] ?? null;
      if (isStaleStateSnapshot(snapshotCursor, reportCursor, stateCursor)) {
        return false;
      }
      if (snapshotCursor) {
        const latest = maxEventCursor(stateCursor, snapshotCursor);
        if (latest) lastStateCursorRef.current[key] = latest;
      }
      const prefix = `${key}:`;
      let conditionals: DeskConditionalOrder[] = next.perp?.conditionals ?? [];
      if (next.perp && optimisticConditionalIdsRef.current.size > 0) {
        conditionals = conditionals.map((entry) => {
          const optimisticKey = `${prefix}${entry.id}`;
          if (!optimisticConditionalIdsRef.current.has(optimisticKey)) return entry;
          if (isConditionalTerminal(entry.state)) {
            optimisticConditionalIdsRef.current.delete(optimisticKey);
            return entry;
          }
          return { ...entry, state: "cancel_pending" };
        }) as DeskConditionalOrder[];
        const serverIds = new Set(
          (next.perp.conditionals ?? []).map((entry) => `${prefix}${entry.id}`),
        );
        for (const optimisticKey of [...optimisticConditionalIdsRef.current]) {
          if (optimisticKey.startsWith(prefix) && !serverIds.has(optimisticKey)) {
            optimisticConditionalIdsRef.current.delete(optimisticKey);
          }
        }
      }
      const mergedState =
        next.perp && conditionals !== next.perp.conditionals
          ? { ...next, perp: { ...next.perp, conditionals } }
          : next;
      setSnapshot({
        key,
        state: mergedState,
        positions: mergedState.perp?.positions ?? null,
        transfers: mergedState.perp?.transfers ?? [],
        conditionals,
      });
      stateRef.current = { key, state: mergedState };
      stateLoadedKeyRef.current = key;
      stateFailures.current = 0;
      clearRetry();
      setReconnecting((current) => (current ? false : current));
      setWarning(null);

      // An accepted fresh snapshot that no longer contains the old sequence
      // confirms a cancel or a reprice amend; same-price amends confirm once
      // the amended terms are present.
      setPendingCancelsRaw((current) => {
        let changed = false;
        const nextPending = { ...current };
        for (const mapKey of Object.keys(nextPending)) {
          if (!mapKey.startsWith(prefix)) continue;
          const sequence = Number(mapKey.slice(prefix.length));
          if (!hasOrderSequence(mergedState, sequence)) {
            delete nextPending[mapKey];
            changed = true;
          }
        }
        return changed ? nextPending : current;
      });
      setPendingAmendsRaw((current) => {
        let changed = false;
        const nextPending = { ...current };
        for (const mapKey of Object.keys(nextPending)) {
          if (!mapKey.startsWith(prefix)) continue;
          const sequence = Number(mapKey.slice(prefix.length));
          const overlay = nextPending[mapKey];
          const entry = findOrderEntry(mergedState, sequence);
          if (!entry) {
            delete nextPending[mapKey];
            changed = true;
            continue;
          }
          const priceMatches =
            !overlay?.price || sameDecimal(entry.order.price, overlay.price);
          const volumeMatches =
            !overlay?.volume || sameDecimal(entry.order.volume, overlay.volume);
          if (priceMatches && volumeMatches && (overlay?.price || overlay?.volume)) {
            delete nextPending[mapKey];
            changed = true;
          }
        }
        return changed ? nextPending : current;
      });
      return true;
    },
    [clearRetry],
  );

  // One authoritative per-user snapshot. Requests are serialized through a
  // promise chain; each response is gated by target/user and by its engine
  // event cursor so stale cached reads cannot overwrite newer patches.
  const refreshState = useCallback(
    (options: { fresh?: boolean } = {}): Promise<void> => {
      const reqTarget = targetRef.current;
      const reqUser = userIdRef.current;
      const key = deskSessionKey(reqTarget, reqUser);
      const fresh = Boolean(options.fresh);
      const run = async () => {
        if (document.hidden) return;
        if (!reqTarget || deskSessionKey(targetRef.current, userIdRef.current) !== key) {
          return;
        }
        const request = requestGate.current.begin(reqTarget, reqUser);
        try {
          const next = await desk.getState(reqTarget, 20, reqUser, { fresh });
          if (
            requestGate.current.isCurrent(request) &&
            activeKeyRef.current === request.key
          ) {
            const applied = applyState(request.key, next);
            if (applied) return;
            stateFailures.current = 0;
            clearRetry();
            setReconnecting((current) => (current ? false : current));
          }
        } catch {
          if (
            requestGate.current.isCurrent(request) &&
            activeKeyRef.current === request.key
          ) {
            stateFailures.current += 1;
            if (stateFailures.current >= 3) setReconnecting(true);
            if (
              stateLoadedKeyRef.current !== request.key &&
              retryTimer.current === undefined
            ) {
              const delay = Math.min(
                STATE_RETRY_MAX_MS,
                STATE_RETRY_INITIAL_MS * 2 ** Math.min(stateFailures.current - 1, 4),
              );
              retryTimer.current = window.setTimeout(() => {
                retryTimer.current = undefined;
                void refreshStateRef.current({ fresh: true });
              }, delay);
            }
          }
        }
      };
      const chained = stateChainRef.current.catch(() => undefined).then(run);
      stateChainRef.current = chained.catch(() => undefined);
      return chained;
    },
    [applyState, clearRetry],
  );
  refreshStateRef.current = refreshState;

  const reconcileFreshState = useCallback(
    async (
      key: string,
      predicate: (state: DeskState) => boolean,
    ): Promise<boolean> => {
      for (let attempt = 0; attempt < FRESH_RETRY_ATTEMPTS; attempt += 1) {
        if (deskSessionKey(targetRef.current, userIdRef.current) !== key) return false;
        await refreshStateRef.current({ fresh: true });
        if (deskSessionKey(targetRef.current, userIdRef.current) !== key) return false;
        const current = stateRef.current;
        if (current?.key === key && predicate(current.state)) return true;
        const delayMs = Math.min(FRESH_RETRY_MAX_MS, FRESH_RETRY_BASE_MS * (attempt + 1));
        await sleep(delayMs);
      }
      const current = stateRef.current;
      return Boolean(current?.key === key && predicate(current.state));
    },
    [],
  );

  // A target or user change hides the old snapshot in the same render (via
  // snapshot.key) and clears transient notices. In-flight requests are dropped
  // by the request gate.
  useEffect(() => {
    stateFailures.current = 0;
    clearRetry();
    setReconnecting(false);
    setWarning(null);
  }, [activeKey, clearRetry]);

  // The target catalog comes from the shared Binance exchangeInfo discovery
  // in `MarketFeedProvider`; phases refresh on tab visibility or after a
  // rejected order (`refreshPhases`), with no dedicated target-phase API.
  const refreshTargetPhases = useCallback(async () => {
    try {
      await refreshCatalog();
    } catch {
      // Keep the last good catalog through a transient BFF restart.
    }
  }, [refreshCatalog]);

  // ---- initial snapshot on target/user/session change ----
  useEffect(() => {
    if (!symbol || !enabled) return;
    connectedKeyRef.current = null;
    stateFailures.current = 0;
    void refreshState({ fresh: true });
  }, [symbol, target, userId, enabled, refreshState]);

  // The first socket connect is covered by the initial snapshot read; only a
  // real reconnect after a drop reconciles the per-user state.
  useEffect(() => {
    if (!privateFeed.connected) return;
    if (connectedKeyRef.current === activeKey) {
      void refreshState({ fresh: true });
    } else {
      connectedKeyRef.current = activeKey;
    }
  }, [privateFeed.connected, activeKey, refreshState]);

  useEffect(() => () => clearRetry(), [clearRetry]);

  // Notify on pending -> triggered conditional transitions from either a
  // pushed order frame or an authoritative state read (deduped by key/state).
  useEffect(() => {
    const liveIds = new Set<string>();
    for (const entry of conditionals) {
      const mapKey = `${activeKey}:${entry.id}`;
      liveIds.add(mapKey);
      const previous = seenConditionals.current.get(mapKey);
      seenConditionals.current.set(mapKey, entry.state);
      if (previous === "pending" && entry.state === "triggered") {
        notify(
          {
            kind: "triggered",
            tone: "good",
            title: "Conditional order triggered",
            message: `${entry.trigger_kind === "take_profit" ? "Take profit" : "Stop loss"} ${entry.side === "buy" ? "Buy" : "Sell"} ${entry.volume} triggered at ${entry.trigger_price}`,
            symbol: targetDisplaySymbol || undefined,
            orderId: entry.id,
            side: entry.side === "buy" ? "Buy" : "Sell",
            price: entry.price,
            qty: entry.volume,
          },
          { userId, account: notificationAccount },
        );
      }
    }
    if (seenConditionals.current.size > 2_000) {
      for (const mapKey of [...seenConditionals.current.keys()]) {
        if (mapKey.startsWith(`${activeKey}:`) && !liveIds.has(mapKey)) {
          seenConditionals.current.delete(mapKey);
        }
      }
    }
  }, [
    conditionals,
    activeKey,
    notify,
    userId,
    notificationAccount,
    targetDisplaySymbol,
  ]);

  const trackIntent = useCallback(
    async (pending: PendingDeskOrder) => {
      const key = deskSessionKey(pending.target, pending.userId);
      for (let attempt = 0; attempt < INTENT_POLL_ATTEMPTS; attempt += 1) {
        await sleep(INTENT_POLL_MS);
        if (deskSessionKey(targetRef.current, userIdRef.current) !== key) {
          setPendingOrders((current) =>
            removePendingOrder(current, pending.target, pending.userId, pending.intentId),
          );
          return;
        }
        try {
          const status = await desk.getOrderStatus(pending.target, pending.intentId);
          if (deskSessionKey(targetRef.current, userIdRef.current) !== key) return;
          setPendingOrders((current) =>
            current.map((row) =>
              pendingRowKey(row) === pendingRowKey(pending)
                ? { ...row, status: status.state }
                : row,
            ),
          );
          if (intentStatusResolved(status)) {
            const terminal = isTerminalOrderState(status.state);
            const expectedSequence = status.engine_sequence ?? null;
            if (!terminal && expectedSequence !== null) {
              await reconcileFreshState(key, (current) =>
                stateHasExpectedOrder(current, {
                  sequence: expectedSequence,
                  side: pending.side,
                  price: pending.type === "Limit" ? pending.price : null,
                }),
              );
            } else {
              await reconcileFreshState(key, () => true);
            }
            if (deskSessionKey(targetRef.current, userIdRef.current) === key) {
              setPendingOrders((current) =>
                removePendingOrder(current, pending.target, pending.userId, pending.intentId),
              );
            }
            return;
          }
        } catch {
          // The next poll may observe the bind once the dispatcher commits it.
        }
      }
      await reconcileFreshState(key, () => true);
      if (deskSessionKey(targetRef.current, userIdRef.current) === key) {
        setPendingOrders((current) =>
          removePendingOrder(current, pending.target, pending.userId, pending.intentId),
        );
      }
    },
    [reconcileFreshState],
  );

  const place = useCallback(
    async (body: Omit<PlaceBody, "user_id" | "target">) => {
      const payload = { ...body, user_id: userId, target };
      const key = deskSessionKey(target, userId);
      const result = await desk.place(payload);
      const pending = pendingOrderFromResponse(payload, result, target, userId);
      if (pending) {
        setPendingOrders((current) => [
          pending,
          ...current.filter((row) => pendingRowKey(row) !== pendingRowKey(pending)),
        ]);
        void trackIntent(pending);
        return result;
      }
      const rejected = (result.events ?? []).some((event) => event.kind === "rejected");
      if (!rejected && !result.error) {
        const expectedSequence = result.sequence ?? null;
        if (expectedSequence !== null) {
          await reconcileFreshState(key, (current) =>
            stateHasExpectedOrder(current, {
              sequence: expectedSequence,
              side: body.side,
              price: body.type === "Limit" ? (body.price ?? null) : null,
            }),
          );
        } else {
          await reconcileFreshState(key, () => true);
        }
      } else {
        void refreshStateRef.current({ fresh: true });
      }
      return result;
    },
    [userId, target, trackIntent, reconcileFreshState],
  );

  const placeConditional = useCallback(
    async (body: Omit<ConditionalBody, "user_id" | "target">) => {
      const result = await desk.placeConditional({ ...body, user_id: userId, target });
      const key = deskSessionKey(target, userId);
      await reconcileFreshState(key, (current) =>
        (current.perp?.conditionals ?? []).some((entry) => entry.id === result.order_id),
      );
      return result;
    },
    [userId, target, reconcileFreshState],
  );

  const cancelConditional = useCallback(
    async (entry: DeskConditionalOrder) => {
      const key = deskSessionKey(target, userId);
      markPendingConditional(key, entry.id, "cancel_pending", true);
      try {
        const result = await desk.cancelConditional(target, userId, entry.id);
        if (isConditionalTerminal(result.state)) {
          optimisticConditionalIdsRef.current.delete(`${key}:${entry.id}`);
          markPendingConditional(key, entry.id, result.state, false);
          return result;
        }
        // Keep the optimistic cancel_pending overlay until a fresh snapshot
        // shows this conditional terminal.
        void (async () => {
          const reflected = await reconcileFreshState(key, (current) => {
            const row = (current.perp?.conditionals ?? []).find((item) => item.id === entry.id);
            return Boolean(row && isConditionalTerminal(row.state));
          });
          if (
            !reflected &&
            deskSessionKey(targetRef.current, userIdRef.current) === key
          ) {
            setWarning(`conditional ${entry.id}: waiting for the ledger to confirm cancellation`);
          }
        })();
        return result;
      } catch (error) {
        optimisticConditionalIdsRef.current.delete(`${key}:${entry.id}`);
        setSnapshot((current) => {
          if (!current || current.key !== key) return current;
          const conditionals = current.conditionals.map((row) =>
            row.id === entry.id ? entry : row,
          );
          const nextState = current.state.perp
            ? { ...current.state, perp: { ...current.state.perp, conditionals } }
            : current.state;
          stateRef.current = { key, state: nextState };
          return { ...current, state: nextState, conditionals };
        });
        void refreshStateRef.current({ fresh: true });
        throw error;
      }
    },
    [target, userId, markPendingConditional, reconcileFreshState],
  );

  const cancelOrder = useCallback(
    async (entry: DeskOrderEntry) => {
      const sequence = entry.order.sequence;
      const key = deskSessionKey(target, userId);
      setPendingCancelsRaw((current) => ({
        ...current,
        [`${key}:${sequence}`]: true,
      }));
      try {
        const result = await desk.cancel({
          user_id: userId,
          target,
          side: entry.order.side,
          price: entry.order.price,
          sequence,
        });
        const rejected = result.events?.find((event) => event.kind === "rejected");
        if (result.error || rejected) {
          const message = result.error || rejected?.reason || "engine rejected the cancel";
          setWarning(`cancel ${sequence}: ${message}`);
          throw new Error(message);
        }
        void (async () => {
          let failed: string | null = null;
          const intentId = result.intent_id?.trim();
          const stateName = (result.state ?? "").toLowerCase();
          const stillPending =
            stateName.includes("pending") || result.status === "PENDING_CANCEL";
          if (intentId && stillPending) {
            for (let attempt = 0; attempt < INTENT_POLL_ATTEMPTS; attempt += 1) {
              await sleep(INTENT_POLL_MS);
              if (deskSessionKey(targetRef.current, userIdRef.current) !== key) return;
              try {
                const status = await desk.getOrderStatus(target, intentId);
                const outcome = cancelStatusOutcome(status);
                if (outcome === "rejected") {
                  failed = status.cancel ?? "cancel_rejected";
                  break;
                }
                if (outcome === "resolved") break;
              } catch {
                // The next poll may observe the terminal event.
              }
            }
          }
          if (failed) {
            setWarning(`cancel ${sequence}: ${failed}`);
            await reconcileFreshState(key, () => true);
            clearPendingCancel(key, sequence);
            return;
          }
          const reflected = await reconcileFreshState(
            key,
            (current) => !hasOrderSequence(current, sequence),
          );
          if (deskSessionKey(targetRef.current, userIdRef.current) !== key) return;
          if (reflected) {
            clearPendingCancel(key, sequence);
          } else {
            // Keep the row visibly disabled as "Cancel pending" until a later
            // snapshot confirms the terminal state.
            setWarning(`cancel ${sequence}: waiting for fresh state to confirm the cancellation`);
          }
        })();
        return result;
      } catch (error) {
        clearPendingCancel(key, sequence);
        const message = error instanceof Error ? error.message : String(error);
        setWarning(`cancel ${sequence}: ${message}`);
        void refreshStateRef.current({ fresh: true });
        throw error;
      }
    },
    [userId, target, clearPendingCancel, reconcileFreshState],
  );

  const amendOrder = useCallback(
    async (entry: DeskOrderEntry, newPrice: string | null, newVolume: string | null) => {
      const sequence = entry.order.sequence;
      const key = deskSessionKey(target, userId);
      const overlay: PendingAmendOverlay = {};
      if (newPrice) overlay.price = newPrice;
      if (newVolume) overlay.volume = newVolume;
      setPendingAmendsRaw((current) => ({
        ...current,
        [`${key}:${sequence}`]: overlay,
      }));
      const body: Parameters<typeof desk.amend>[0] = {
        user_id: userId,
        target,
        side: entry.order.side,
        price: entry.order.price,
        sequence,
      };
      if (newPrice) body.new_price = newPrice;
      if (newVolume) body.new_volume = newVolume;
      try {
        const result = await desk.amend(body);
        const rejected = result.events?.find((event) => event.kind === "rejected");
        if (result.error || rejected) {
          const message = result.error || rejected?.reason || "engine rejected the amend";
          setWarning(`amend ${sequence}: ${message}`);
          throw new Error(message);
        }
        void (async () => {
          let failed: string | null = null;
          const intentId = result.intent_id?.trim();
          const stateName = (result.state ?? "").toLowerCase();
          let targetSequence = result.sequence ?? sequence;
          const stillPending =
            stateName.includes("pending") || result.status === "PENDING_AMEND";
          if (intentId && stillPending) {
            for (let attempt = 0; attempt < INTENT_POLL_ATTEMPTS; attempt += 1) {
              await sleep(INTENT_POLL_MS);
              if (deskSessionKey(targetRef.current, userIdRef.current) !== key) return;
              try {
                const status = await desk.getOrderStatus(target, intentId);
                const outcome = amendStatusOutcome(status);
                if (outcome === "rejected") {
                  failed = status.amend ?? "amend_rejected";
                  break;
                }
                if (outcome === "resolved") {
                  targetSequence = status.engine_sequence ?? targetSequence;
                  break;
                }
              } catch {
                // The next poll may observe the confirmed amend.
              }
            }
          }
          if (failed) {
            setWarning(`amend ${sequence}: ${failed}`);
            await reconcileFreshState(key, () => true);
            clearPendingAmend(key, sequence);
            return;
          }
          const expectedPrice = newPrice ?? entry.order.price;
          const expectedVolume = newVolume ?? null;
          const reflected = await reconcileFreshState(key, (current) =>
            stateHasExpectedOrder(current, {
              sequence: targetSequence,
              side: entry.order.side,
              price: expectedPrice,
              volume: expectedVolume,
            }),
          );
          if (deskSessionKey(targetRef.current, userIdRef.current) !== key) return;
          if (reflected) {
            clearPendingAmend(key, sequence);
          } else {
            setWarning(`amend ${sequence}: waiting for fresh state to reflect the amended order`);
          }
        })();
        return result;
      } catch (error) {
        clearPendingAmend(key, sequence);
        const message = error instanceof Error ? error.message : String(error);
        setWarning(`amend ${sequence}: ${message}`);
        void refreshStateRef.current({ fresh: true });
        throw error;
      }
    },
    [userId, target, clearPendingAmend, reconcileFreshState],
  );

  const walletTransfer = useCallback(
    async (direction: "deposit" | "withdraw", amount: string) => {
      const result = await desk.walletTransfer({
        user_id: userId,
        target,
        direction,
        amount,
        client_transfer_id: desk.newClientId(),
      });
      notifyTransferResult(result, { userId, account: notificationAccount });
      void refreshStateRef.current({ fresh: true });
      return result;
    },
    [userId, target, notifyTransferResult, notificationAccount],
  );

  const togglePause = useCallback(() => {
    setPaused((current) => !current);
  }, []);

  return {
    backends,
    state,
    assets: privateFeed.assets,
    positions,
    transfers,
    conditionals,
    isPerp,
    events: privateFeed.events,
    cursor: privateFeed.cursor,
    paused,
    reconnecting,
    catalogError: backends ? null : catalogError,
    warning: warning ?? privateFeed.warning,
    pendingOrders,
    pendingCancelSequences,
    pendingAmendOrders,
    lastOrderReport,
    togglePause,
    resetEvents: privateFeed.reset,
    refreshPhases: refreshTargetPhases,
    place,
    placeConditional,
    cancelConditional,
    cancelOrder,
    amendOrder,
    walletTransfer,
  };
}
