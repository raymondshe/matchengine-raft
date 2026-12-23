// Order-desk state: the BFF REST loops from `order_system/web/app.js` ported
// to React. State is event-driven (one fresh read on session start, a write or
// a private-socket reconnect), with versioned snapshots so an older cached
// response can never overwrite a newer executionReport patch.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useMarketFeed } from "./useMarketFeed";
import { useNotifications } from "./useNotifications";
import { usePrivateFeed } from "./usePrivateFeed";
import { notificationSymbolForTarget } from "../lib/notifications";
import { feedSymbolForTarget } from "../lib/catalog";
import * as desk from "../lib/desk";
import { patchDeskAccountState } from "../lib/deskPatch";
import {
  intentStatusResolved,
  pendingOrderFromResponse,
  pendingRowKey,
  removePendingOrder,
  type PendingDeskOrder,
} from "../lib/orderTracking";
import {
  amendStatusOutcome,
  applyStateSnapshot,
  cancelStatusOutcome,
  hasOrderSequence,
  isConditionalTerminal,
  isTerminalOrderState,
  maxEventCursor,
  reduceOrderReport,
  reportEventCursor,
  reportPendingClearance,
  retryFreshState,
  stateHasExpectedOrder,
  type EventCursor,
  type PendingAmendOverlay,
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

export type { PendingAmendOverlay } from "../lib/stateFreshness";

export interface DeskSnapshot {
  backends: DeskBackends | null;
  state: DeskState | null;
  assets: DeskAssets | null;
  positions: DeskPerpPosition[] | null;
  transfers: DeskWalletTransfer[];
  conditionals: DeskConditionalOrder[];
  /** True for leveraged derivatives (perpetual and delivery). */
  isPerp: boolean;
  /** True when the active target is an inverse coin-margined delivery future. */
  isDelivery: boolean;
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
const ORDER_REFRESH_DEBOUNCE_MS = 350;
const ORDER_REFRESH_MAX_WAIT_MS = 1_500;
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
  const pendingCancelsRef = useRef<Record<string, true>>({});
  const pendingAmendsRef = useRef<Record<string, PendingAmendOverlay>>({});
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
  const viewRef = useRef<{
    key: string;
    state: DeskState;
    conditionals: DeskConditionalOrder[];
  } | null>(null);
  const lastReportCursorRef = useRef<Record<string, EventCursor>>({});
  const lastStateCursorRef = useRef<Record<string, EventCursor>>({});
  const lastLedgerSeqRef = useRef<Record<string, number>>({});
  const optimisticConditionalIdsRef = useRef<Set<string>>(new Set());
  const requestGate = useRef(new SessionRequestGate());
  const stateLoadedKeyRef = useRef("");
  const refreshStateRef = useRef<(options?: { fresh?: boolean }) => Promise<void>>(
    () => Promise.resolve(),
  );
  const connectedKeyRef = useRef<string | null>(null);
  const retryTimer = useRef<number | undefined>(undefined);
  const orderRefreshTimer = useRef<number | undefined>(undefined);
  const orderRefreshBurstStart = useRef<number | null>(null);
  const seenConditionals = useRef(new Map<string, string>());

  const target = useMemo(() => {
    if (!symbol) return "";
    const targets = backends?.targets ?? [];
    const match = targets.find(
      (entry) => entry.id === symbol || feedSymbolForTarget(entry) === symbol,
    );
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

  const activeProduct = useMemo(
    () =>
      (backends?.targets ?? []).find((entry) => entry.id === target || feedSymbolForTarget(entry) === target)
        ?.product,
    [backends, target],
  );
  const isPerp = activeProduct === "perpetual" || activeProduct === "delivery";
  const isDelivery = activeProduct === "delivery";
  const notificationAccount = isDelivery ? "delivery" : isPerp ? "perp" : "spot";
  const targetDisplaySymbol = useMemo(() => {
    const spec = (backends?.targets ?? []).find(
      (entry) => entry.id === target || feedSymbolForTarget(entry) === target,
    );
    return notificationSymbolForTarget(spec, target);
  }, [backends, target]);

  const clearRetry = useCallback(() => {
    if (retryTimer.current !== undefined) {
      window.clearTimeout(retryTimer.current);
      retryTimer.current = undefined;
    }
  }, []);

  const clearOrderRefresh = useCallback(() => {
    if (orderRefreshTimer.current !== undefined) {
      window.clearTimeout(orderRefreshTimer.current);
      orderRefreshTimer.current = undefined;
    }
    orderRefreshBurstStart.current = null;
  }, []);

  // Private execution reports carry no freeze/economics and patch rows
  // locally. Reconcile a fresh `/state` read after reports: trailing debounce
  // plus a bounded max wait so sustained market-maker traffic still refreshes.
  const scheduleOrderRefresh = useCallback(() => {
    const now = Date.now();
    if (orderRefreshBurstStart.current === null) orderRefreshBurstStart.current = now;
    const due = Math.min(
      now + ORDER_REFRESH_DEBOUNCE_MS,
      orderRefreshBurstStart.current + ORDER_REFRESH_MAX_WAIT_MS,
    );
    if (orderRefreshTimer.current !== undefined) {
      window.clearTimeout(orderRefreshTimer.current);
    }
    orderRefreshTimer.current = window.setTimeout(() => {
      orderRefreshTimer.current = undefined;
      orderRefreshBurstStart.current = null;
      void refreshStateRef.current({ fresh: true });
    }, Math.max(0, due - now));
  }, []);

  const clearPendingCancel = useCallback((key: string, sequence: number) => {
    const mapKey = `${key}:${sequence}`;
    const current = pendingCancelsRef.current;
    if (!(mapKey in current)) return;
    const next = { ...current };
    delete next[mapKey];
    pendingCancelsRef.current = next;
    setPendingCancelsRaw(next);
  }, []);

  const clearPendingAmend = useCallback((key: string, sequence: number) => {
    const mapKey = `${key}:${sequence}`;
    const current = pendingAmendsRef.current;
    if (!(mapKey in current)) return;
    const next = { ...current };
    delete next[mapKey];
    pendingAmendsRef.current = next;
    setPendingAmendsRaw(next);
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
      const current = viewRef.current;
      if (!current || current.key !== key) return;
      const conditionals = current.conditionals.map((entry) =>
        entry.id === id && nextState ? { ...entry, state: nextState } : entry,
      );
      const nextStateObj = current.state.perp
        ? { ...current.state, perp: { ...current.state.perp, conditionals } }
        : current.state;
      viewRef.current = { key, state: nextStateObj, conditionals };
      stateRef.current = { key, state: nextStateObj };
      setSnapshot((snapshot) =>
        snapshot && snapshot.key === key
          ? { ...snapshot, state: nextStateObj, conditionals }
          : snapshot,
      );
    },
    [],
  );

  const applyOrderReport = useCallback(
    (report: DeskOrderReport) => {
      const key = activeKeyRef.current;
      const current = viewRef.current;
      if (!current || current.key !== key) {
        // No snapshot for this session yet; still advance the cursor guard so
        // a delayed cached snapshot from before this report cannot win.
        const cursor = reportEventCursor(report);
        if (cursor) {
          const next = maxEventCursor(lastReportCursorRef.current[key], cursor);
          if (next) lastReportCursorRef.current[key] = next;
        }
        notifyOrderReport(
          report,
          { userId, account: notificationAccount },
          targetDisplaySymbol || undefined,
        );
        setLastReport({ key, report });
        const clearance = reportPendingClearance(report);
        if (clearance.clearCancels) {
          for (const id of clearance.ids) clearPendingCancel(key, id);
        }
        if (clearance.clearAmends) {
          for (const id of clearance.ids) clearPendingAmend(key, id);
        }
        scheduleOrderRefresh();
        return;
      }
      const reduction = reduceOrderReport(
        { state: current.state, conditionals: current.conditionals },
        report,
        lastReportCursorRef.current[key] ?? null,
        lastStateCursorRef.current[key] ?? null,
      );
      if (!reduction.applied) return;
      if (reduction.nextReportCursor) {
        lastReportCursorRef.current[key] = reduction.nextReportCursor;
      }
      notifyOrderReport(
        report,
        { userId, account: notificationAccount },
        targetDisplaySymbol || undefined,
      );
      setLastReport({ key, report });
      for (const id of reduction.clearedCancels) clearPendingCancel(key, id);
      for (const id of reduction.clearedAmends) clearPendingAmend(key, id);
      if (reduction.conditionals !== current.conditionals) {
        for (const entry of reduction.conditionals) {
          if (isConditionalTerminal(entry.state)) {
            optimisticConditionalIdsRef.current.delete(`${key}:${entry.id}`);
          }
        }
      }
      if (
        reduction.state === current.state &&
        reduction.conditionals === current.conditionals
      ) {
        return;
      }
      if (reduction.state !== current.state) scheduleOrderRefresh();
      viewRef.current = {
        key,
        state: reduction.state,
        conditionals: reduction.conditionals,
      };
      stateRef.current = { key, state: reduction.state };
      setSnapshot((snapshot) =>
        snapshot && snapshot.key === key
          ? {
              ...snapshot,
              state: reduction.state,
              conditionals: reduction.conditionals,
            }
          : snapshot,
      );
    },
    [
      notifyOrderReport,
      clearPendingCancel,
      clearPendingAmend,
      scheduleOrderRefresh,
      userId,
      notificationAccount,
      targetDisplaySymbol,
    ],
  );

  // Private-stream ACCOUNT_UPDATE is the live source for perp balance,
  // positions, mark/risk; patching here avoids full state polls on every fill.
  const applyAccountUpdate = useCallback((update: DeskAccountUpdate) => {
    const key = activeKeyRef.current;
    const current = viewRef.current;
    if (!current || current.key !== key) return;
    const positions = current.state.perp?.positions ?? null;
    const next = patchDeskAccountState(
      current.state,
      positions,
      update,
      userIdRef.current,
    );
    if (next.state === current.state && next.positions === positions) {
      return;
    }
    const nextView = {
      key,
      state: next.state,
      conditionals: current.conditionals,
    };
    viewRef.current = nextView;
    stateRef.current = { key, state: next.state };
    setSnapshot((snapshot) =>
      snapshot && snapshot.key === key
        ? { ...snapshot, state: next.state, positions: next.positions }
        : snapshot,
    );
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
      const reduction = applyStateSnapshot({
        key,
        next,
        lastReportCursor: lastReportCursorRef.current[key] ?? null,
        lastStateCursor: lastStateCursorRef.current[key] ?? null,
        lastLedgerSeq: lastLedgerSeqRef.current[key] ?? null,
        pendingCancels: pendingCancelsRef.current,
        pendingAmends: pendingAmendsRef.current,
        optimisticConditionalKeys: optimisticConditionalIdsRef.current,
      });
      if (!reduction.applied) return false;
      if (reduction.stateCursor) {
        lastStateCursorRef.current[key] = reduction.stateCursor;
      }
      if (reduction.ledgerSeq !== null) {
        lastLedgerSeqRef.current[key] = reduction.ledgerSeq;
      }
      optimisticConditionalIdsRef.current = reduction.optimisticConditionalKeys;
      viewRef.current = {
        key,
        state: reduction.state,
        conditionals: reduction.conditionals,
      };
      stateRef.current = { key, state: reduction.state };
      setSnapshot({
        key,
        state: reduction.state,
        positions: reduction.state.perp?.positions ?? null,
        transfers: reduction.state.perp?.transfers ?? [],
        conditionals: reduction.conditionals,
      });
      stateLoadedKeyRef.current = key;
      stateFailures.current = 0;
      clearRetry();
      setReconnecting((current) => (current ? false : current));
      setWarning(null);
      if (reduction.pendingCancels !== pendingCancelsRef.current) {
        pendingCancelsRef.current = reduction.pendingCancels;
        setPendingCancelsRaw(reduction.pendingCancels);
      }
      if (reduction.pendingAmends !== pendingAmendsRef.current) {
        pendingAmendsRef.current = reduction.pendingAmends;
        setPendingAmendsRaw(reduction.pendingAmends);
      }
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
    (key: string, predicate: (state: DeskState) => boolean): Promise<boolean> =>
      retryFreshState(
        key,
        () => deskSessionKey(targetRef.current, userIdRef.current),
        () => refreshStateRef.current({ fresh: true }),
        () => stateRef.current,
        predicate,
        {
          attempts: FRESH_RETRY_ATTEMPTS,
          baseMs: FRESH_RETRY_BASE_MS,
          maxMs: FRESH_RETRY_MAX_MS,
          sleep,
        },
      ),
    [],
  );

  // A target or user change hides the old snapshot in the same render (via
  // snapshot.key) and clears transient notices. In-flight requests are dropped
  // by the request gate.
  useEffect(() => {
    stateFailures.current = 0;
    clearRetry();
    clearOrderRefresh();
    setReconnecting(false);
    setWarning(null);
  }, [activeKey, clearRetry, clearOrderRefresh]);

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

  useEffect(() => () => {
    clearRetry();
    clearOrderRefresh();
  }, [clearRetry, clearOrderRefresh]);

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
        // The ledger sequence advanced when this conditional was cancelled.
        // Any in-flight snapshot from before the cancel carries an older
        // ledgerSeq and must not roll the row back to pending.
        const updatedSeq = Number(result.updated_seq);
        if (Number.isFinite(updatedSeq) && updatedSeq >= 0) {
          // `updated_seq` is the command sequence before the ledger increments
          // its state sequence; the post-cancel snapshot carries at least
          // `updated_seq + 1`, so any snapshot at or below `updated_seq` is
          // pre-cancel and must be rejected.
          lastLedgerSeqRef.current[key] = Math.max(
            lastLedgerSeqRef.current[key] ?? 0,
            updatedSeq + 1,
          );
        }
        if (isConditionalTerminal(result.state)) {
          optimisticConditionalIdsRef.current.delete(`${key}:${entry.id}`);
          markPendingConditional(key, entry.id, result.state, false);
          return result;
        }
        // Keep the optimistic cancel_pending overlay until a fresh snapshot
        // shows this conditional terminal or drops it.
        void (async () => {
          const reflected = await reconcileFreshState(key, (current) => {
            const row = (current.perp?.conditionals ?? []).find((item) => item.id === entry.id);
            return !row || isConditionalTerminal(row.state);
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
        const current = viewRef.current;
        if (current && current.key === key) {
          const conditionals = current.conditionals.map((row) =>
            row.id === entry.id ? entry : row,
          );
          const nextState = current.state.perp
            ? { ...current.state, perp: { ...current.state.perp, conditionals } }
            : current.state;
          viewRef.current = { key, state: nextState, conditionals };
          stateRef.current = { key, state: nextState };
          setSnapshot((snapshot) =>
            snapshot && snapshot.key === key
              ? { ...snapshot, state: nextState, conditionals }
              : snapshot,
          );
        }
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
      const nextPendingCancels: Record<string, true> = {
        ...pendingCancelsRef.current,
        [`${key}:${sequence}`]: true,
      };
      pendingCancelsRef.current = nextPendingCancels;
      setPendingCancelsRaw(nextPendingCancels);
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
      const nextPendingAmends = {
        ...pendingAmendsRef.current,
        [`${key}:${sequence}`]: overlay,
      };
      pendingAmendsRef.current = nextPendingAmends;
      setPendingAmendsRaw(nextPendingAmends);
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
    isDelivery,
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
