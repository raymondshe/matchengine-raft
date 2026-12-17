// Order-desk state: the BFF REST loops from `order_system/web/app.js` ported
// to React. State is event-driven (one read on session start, a write or a
// private-socket reconnect), with a separate compact lifecycle refresh.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useMarketFeed } from "./useMarketFeed";
import { useNotifications } from "./useNotifications";
import { usePrivateFeed } from "./usePrivateFeed";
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
  const [lastReport, setLastReport] = useState<{
    key: string;
    report: DeskOrderReport;
  } | null>(null);
  const [paused, setPaused] = useState(false);
  const [warning, setWarning] = useState<string | null>(null);
  const [reconnecting, setReconnecting] = useState(false);
  const stateFailures = useRef(0);
  const inFlight = useRef(false);
  const pendingRefresh = useRef(false);
  const requestGate = useRef(new SessionRequestGate());
  const stateLoadedKeyRef = useRef("");
  const refreshStateRef = useRef<() => Promise<void>>(() => Promise.resolve());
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
  const lastOrderReport =
    lastReport && lastReport.key === activeKey ? lastReport.report : null;

  const isPerp = useMemo(
    () =>
      (backends?.targets ?? []).some(
        (entry) => entry.id === target && entry.product === "perpetual",
      ),
    [backends, target],
  );

  const applyOrderReport = useCallback(
    (report: DeskOrderReport) => {
      const key = activeKeyRef.current;
      notifyOrderReport(report);
      setLastReport({ key, report });
      setSnapshot((current) => {
        if (!current || current.key !== activeKeyRef.current) return current;
        const conditionals = patchDeskConditionals(current.conditionals, report);
        const patched = patchDeskStateOrder(current.state, report);
        const state =
          conditionals !== current.conditionals && patched.perp
            ? { ...patched, perp: { ...patched.perp, conditionals } }
            : patched;
        return conditionals === current.conditionals && state === current.state
          ? current
          : { ...current, state, conditionals };
      });
    },
    [notifyOrderReport],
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
      return next.state === current.state && next.positions === current.positions
        ? current
        : { ...current, state: next.state, positions: next.positions };
    });
  }, []);

  const privateFeed = usePrivateFeed(
    target,
    userId,
    enabled && Boolean(target),
    paused,
    { onOrder: applyOrderReport, onAccount: applyAccountUpdate },
  );

  const clearRetry = useCallback(() => {
    if (retryTimer.current !== undefined) {
      window.clearTimeout(retryTimer.current);
      retryTimer.current = undefined;
    }
  }, []);

  const applyState = useCallback(
    (key: string, next: DeskState) => {
      setSnapshot({
        key,
        state: next,
        positions: next.perp?.positions ?? null,
        transfers: next.perp?.transfers ?? [],
        conditionals: next.perp?.conditionals ?? [],
      });
      stateLoadedKeyRef.current = key;
      stateFailures.current = 0;
      clearRetry();
      setReconnecting((current) => (current ? false : current));
      setWarning(null);
    },
    [clearRetry],
  );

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
        notify({
          kind: "triggered",
          tone: "good",
          title: "Conditional order triggered",
          message: `${entry.trigger_kind === "take_profit" ? "Take profit" : "Stop loss"} ${entry.side} ${entry.volume} triggered at ${entry.trigger_price}`,
          symbol: activeKey.split(":")[0],
          orderId: entry.id,
          side: entry.side === "buy" ? "Buy" : "Sell",
          price: entry.price,
          qty: entry.volume,
        });
      }
    }
    if (seenConditionals.current.size > 2_000) {
      for (const mapKey of [...seenConditionals.current.keys()]) {
        if (mapKey.startsWith(`${activeKey}:`) && !liveIds.has(mapKey)) {
          seenConditionals.current.delete(mapKey);
        }
      }
    }
  }, [conditionals, activeKey, notify]);

  // One authoritative per-user snapshot. Every call begins a request
  // generation; stale responses from an earlier target/user are ignored and a
  // queued refresh always reruns with the latest target/user refs.
  const refreshState = useCallback(async () => {
    if (document.hidden) return;
    const first = requestGate.current.begin(target, userId);
    if (inFlight.current) {
      pendingRefresh.current = true;
      return;
    }
    inFlight.current = true;
    let request = first;
    let reqTarget = target;
    let reqUser = userId;
    try {
      for (;;) {
        try {
          const next = await desk.getState(reqTarget, 20, reqUser);
          if (
            requestGate.current.isCurrent(request) &&
            activeKeyRef.current === request.key
          ) {
            applyState(request.key, next);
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
                void refreshStateRef.current();
              }, delay);
            }
          }
        }
        if (!pendingRefresh.current) break;
        pendingRefresh.current = false;
        reqTarget = targetRef.current;
        reqUser = userIdRef.current;
        request = requestGate.current.begin(reqTarget, reqUser);
      }
    } finally {
      inFlight.current = false;
    }
  }, [target, userId, applyState]);
  refreshStateRef.current = refreshState;

  // A target or user change hides the old snapshot in the same render (via
  // snapshot.key) and clears transient notices. In-flight requests are dropped
  // by the request gate.
  useEffect(() => {
    pendingRefresh.current = false;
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
    void refreshState();
  }, [symbol, target, userId, enabled, refreshState]);

  // The first socket connect is covered by the initial snapshot read; only a
  // real reconnect after a drop reconciles the per-user state.
  useEffect(() => {
    if (!privateFeed.connected) return;
    if (connectedKeyRef.current === activeKey) {
      void refreshState();
    } else {
      connectedKeyRef.current = activeKey;
    }
  }, [privateFeed.connected, activeKey, refreshState]);

  useEffect(() => () => clearRetry(), [clearRetry]);

  const afterWrite = useCallback(() => {
    void refreshState();
  }, [refreshState]);

  const trackIntent = useCallback(async (pending: PendingDeskOrder) => {
    const key = deskSessionKey(pending.target, pending.userId);
    for (let attempt = 0; attempt < INTENT_POLL_ATTEMPTS; attempt += 1) {
      await new Promise((resolve) => setTimeout(resolve, INTENT_POLL_MS));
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
          await refreshStateRef.current();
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
    await refreshStateRef.current();
    setPendingOrders((current) =>
      removePendingOrder(current, pending.target, pending.userId, pending.intentId),
    );
  }, []);

  const place = useCallback(
    async (body: Omit<PlaceBody, "user_id" | "target">) => {
      const payload = { ...body, user_id: userId, target };
      const result = await desk.place(payload);
      afterWrite();
      const pending = pendingOrderFromResponse(payload, result, target, userId);
      if (pending) {
        setPendingOrders((current) => [
          pending,
          ...current.filter((row) => pendingRowKey(row) !== pendingRowKey(pending)),
        ]);
        void trackIntent(pending);
      }
      return result;
    },
    [userId, target, afterWrite, trackIntent],
  );

  const placeConditional = useCallback(
    async (body: Omit<ConditionalBody, "user_id" | "target">) => {
      const result = await desk.placeConditional({ ...body, user_id: userId, target });
      afterWrite();
      return result;
    },
    [userId, target, afterWrite],
  );

  const cancelConditional = useCallback(
    async (entry: DeskConditionalOrder) => {
      const result = await desk.cancelConditional(target, userId, entry.id);
      afterWrite();
      return result;
    },
    [userId, target, afterWrite],
  );

  const cancelOrder = useCallback(
    async (entry: DeskOrderEntry) => {
      const sequence = entry.order.sequence;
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
        afterWrite();
        return result;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        setWarning(`cancel ${sequence}: ${message}`);
        throw error;
      }
    },
    [userId, target, afterWrite],
  );

  const amendOrder = useCallback(
    async (entry: DeskOrderEntry, newPrice: string | null, newVolume: string | null) => {
      const sequence = entry.order.sequence;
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
        afterWrite();
        return result;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        setWarning(`amend ${sequence}: ${message}`);
        throw error;
      }
    },
    [userId, target, afterWrite],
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
      notifyTransferResult(result);
      afterWrite();
      return result;
    },
    [userId, target, afterWrite, notifyTransferResult],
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
