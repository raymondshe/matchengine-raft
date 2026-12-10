// Order-desk state: the BFF REST loops from `order_system/web/app.js` ported
// to React. `state` polls every second, the event feed follows the
// `(log_index, ordinal)` cursor every 700 ms with the same reset-on-trim rule,
// and write actions trigger an immediate refresh.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import * as desk from "../lib/desk";
import type {
  ConditionalBody,
  DeskAssets,
  DeskBackends,
  DeskConditionalOrder,
  DeskConditionalResult,
  DeskEvent,
  DeskOrderEntry,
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
  warning: string | null;
  togglePause: () => void;
  resetEvents: () => void;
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

const EVENTS_SOFT_CAP = 5000;
const STATE_INTERVAL_MS = 1000;
const EVENT_INTERVAL_MS = 700;
const EVENT_PAGE_LIMIT = 500;

function compareId(
  a: { log_index: number; ordinal: number },
  b: { log_index: number; ordinal: number },
): number {
  return a.log_index - b.log_index || a.ordinal - b.ordinal;
}

function eventKey(id: { log_index: number; ordinal: number }): string {
  return `${id.log_index}:${id.ordinal}`;
}

export function useDesk(symbol: string | null, userId: number): DeskSnapshot {
  const [backends, setBackends] = useState<DeskBackends | null>(null);
  const [state, setState] = useState<DeskState | null>(null);
  const [assets, setAssets] = useState<DeskAssets | null>(null);
  const [positions, setPositions] = useState<DeskPerpPosition[] | null>(null);
  const [transfers, setTransfers] = useState<DeskWalletTransfer[]>([]);
  const [conditionals, setConditionals] = useState<DeskConditionalOrder[]>([]);
  const [events, setEvents] = useState<DeskEvent[]>([]);
  const [cursor, setCursor] = useState<{ log_index: number; ordinal: number } | null>(null);
  const [paused, setPaused] = useState(false);
  const [warning, setWarning] = useState<string | null>(null);
  const [reconnecting, setReconnecting] = useState(false);
  const stateFailures = useRef(0);

  const eventsRef = useRef(new Map<string, DeskEvent>());
  const cursorRef = useRef<{ log_index: number; ordinal: number } | null>(null);
  const pausedRef = useRef(false);
  const loadingRef = useRef({ state: false, events: false });

  // Target id: the BFF addresses engines by target id; the terminal picks the
  // target whose id matches the market symbol, falling back to the symbol.
  const target = useMemo(() => {
    if (!symbol) return "";
    const targets = backends?.targets ?? [];
    const match = targets.find((entry) => entry.id === symbol);
    return match ? match.id : symbol;
  }, [symbol, backends]);

  const isPerp = useMemo(
    () => (backends?.targets ?? []).some((entry) => entry.id === target && entry.product === "perpetual"),
    [backends, target],
  );

  const applyState = useCallback((next: DeskState) => {
    setState(next);
    if (next.backends) setBackends(next.backends);
    stateFailures.current = 0;
    setReconnecting((current) => (current ? false : current));
    setWarning(null);
  }, []);

  // ---- backends once + whenever the symbol changes before state arrives ----
  useEffect(() => {
    let cancelled = false;
    desk
      .getBackends()
      .then((next) => {
        if (!cancelled) setBackends(next);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, []);

  // ---- state poll ----
  useEffect(() => {
    if (!symbol) return;
    let cancelled = false;
    stateFailures.current = 0;
    setReconnecting(false);
    const tick = async () => {
      if (document.hidden || loadingRef.current.state) return;
      loadingRef.current.state = true;
      try {
        const [next, nextAssets] = await Promise.all([
          desk.getState(target, 20, userId),
          desk.getAssets(target, userId).catch(() => null),
        ]);
        if (!cancelled) {
          applyState(next);
          if (nextAssets) setAssets(nextAssets);
          setPositions(next.perp?.positions ?? null);
          setTransfers(next.perp?.transfers ?? []);
          setConditionals(next.perp?.conditionals ?? []);
        }
      } catch {
        // A roll, navigation or paused laptop can miss one poll. Feed health
        // is shown by the header/footer, never as an error banner: retry on
        // the next tick. Only repeated failures flip the quiet footer status.
        if (cancelled) return;
        stateFailures.current += 1;
        if (stateFailures.current >= 3) setReconnecting(true);
      } finally {
        loadingRef.current.state = false;
      }
    };
    void tick();
    const timer = setInterval(tick, STATE_INTERVAL_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [symbol, target, userId, applyState]);

  // ---- event cursor-follow ----
  const pullEvents = useCallback(
    async (reset: boolean) => {
      if (!symbol || pausedRef.current || document.hidden || loadingRef.current.events) return;
      loadingRef.current.events = true;
      try {
        if (reset) {
          eventsRef.current.clear();
          cursorRef.current = null;
          setEvents([]);
          setCursor(null);
        }
        let localCursor = cursorRef.current;
        let resetOnce = false;
        for (let page = 0; page < 20; page += 1) {
          const response = await desk.getEvents(target, localCursor, EVENT_PAGE_LIMIT);
          if (localCursor && response.oldest_event_id && compareId(response.oldest_event_id, localCursor) > 0) {
            if (resetOnce) break;
            resetOnce = true;
            eventsRef.current.clear();
            localCursor = null;
            setWarning("Event history trimmed; reloaded from the oldest event.");
            continue;
          }
          for (const event of response.events) {
            eventsRef.current.set(eventKey(event.event_id), event);
          }
          const next = response.next_after;
          if (next && localCursor && compareId(next, localCursor) === 0) break;
          if (next) localCursor = next;
          if (!response.has_more) break;
        }
        // Prune old entries beyond the soft cap, keep order.
        if (eventsRef.current.size > EVENTS_SOFT_CAP) {
          const excess = eventsRef.current.size - EVENTS_SOFT_CAP;
          const keys = [...eventsRef.current.keys()].slice(0, excess);
          for (const key of keys) eventsRef.current.delete(key);
        }
        cursorRef.current = localCursor;
        setCursor(localCursor);
        setEvents(
          [...eventsRef.current.values()].sort(
            (a, b) => compareId(a.event_id, b.event_id),
          ),
        );
      } catch {
        // The event cursor is durable; a failed page is simply retried on the
        // next tick. Do not turn a rolling pod or a sleeping laptop into a
        // persistent error banner.
      } finally {
        loadingRef.current.events = false;
      }
    },
    [symbol, target],
  );

  const resetEvents = useCallback(() => {
    eventsRef.current.clear();
    cursorRef.current = null;
    setEvents([]);
    setCursor(null);
    void pullEvents(true);
  }, [pullEvents]);

  useEffect(() => {
    if (!symbol) return;
    // A new symbol means a new engine/shard: its event ids and cursor do not
    // continue the previous target's log, so start from a clean slate.
    resetEvents();
    const timer = setInterval(() => void pullEvents(false), EVENT_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [symbol, pullEvents, resetEvents]);

  useEffect(() => {
    // Polling is suspended while the tab is hidden. Resume immediately on
    // return so a transient warning from before the tab was hidden clears
    // without waiting for the next interval.
    const onVisible = () => {
      if (!document.hidden) void pullEvents(false);
    };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [pullEvents]);

  const afterWrite = useCallback(() => {
    void (async () => {
      try {
        const [next, nextAssets] = await Promise.all([
          desk.getState(target, 20, userId),
          desk.getAssets(target, userId).catch(() => null),
        ]);
        applyState(next);
        if (nextAssets) setAssets(nextAssets);
        setPositions(next.perp?.positions ?? null);
        setTransfers(next.perp?.transfers ?? []);
        setConditionals(next.perp?.conditionals ?? []);
      } catch {
        // the next poll surfaces the failure
      }
      void pullEvents(false);
    })();
  }, [target, userId, applyState, pullEvents]);

  const place = useCallback(
    async (body: Omit<PlaceBody, "user_id" | "target">) => {
      const result = await desk.place({ ...body, user_id: userId, target });
      afterWrite();
      return result;
    },
    [userId, target, afterWrite],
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
      afterWrite();
      return result;
    },
    [userId, target, afterWrite],
  );

  const togglePause = useCallback(() => {
    // Compute outside the updater: StrictMode invokes updaters twice, which
    // would flip the ref twice and desync it from the committed state.
    const next = !pausedRef.current;
    pausedRef.current = next;
    setPaused(next);
  }, []);

  return {
    backends,
    state,
    assets,
    positions,
    transfers,
    conditionals,
    isPerp,
    events,
    cursor,
    paused,
    reconnecting,
    warning,
    togglePause,
    resetEvents,
    place,
    placeConditional,
    cancelConditional,
    cancelOrder,
    amendOrder,
    walletTransfer,
  };
}
