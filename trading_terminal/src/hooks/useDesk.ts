// Order-desk state: the BFF REST loops from `order_system/web/app.js` ported
// to React. `state` polls every second, the event feed follows the
// `(log_index, ordinal)` cursor every 700 ms with the same reset-on-trim rule,
// and write actions trigger an immediate refresh.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { usePrivateFeed } from "./usePrivateFeed";
import { loadCatalog } from "../lib/catalog";
import * as desk from "../lib/desk";
import { patchDeskStateOrder } from "../lib/deskPatch";
import { mergeTargetPhases } from "../lib/targetPhases";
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

// The desk state is event-driven: one initial read, one after each write, a
// debounced read when a private match event touches one of this user's
// orders, and a slow reconciliation. The old 1 s `/demo/api/state` poll is
// gone; public book/trades come from `/md/ws` and balances/events from the
// private socket.
const STATE_FALLBACK_MS = 5_000;
const STATE_RECONCILE_MS = 30_000;
const STATE_EVENT_DEBOUNCE_MS = 1_000;
// The target catalog changes only on a listing/expiry roll. One initial read
// (retried while the BFF is down) plus a slow refresh is enough.
const CATALOG_REFRESH_MS = 60_000;
const CATALOG_RETRY_MAX_MS = 10_000;
// Lightweight lifecycle refresh; the full catalog stays on its 60 s cadence
// and the options view does not need to re-enable the desk state poll (#53f).
const TARGET_PHASE_REFRESH_MS = 5_000;

export function useDesk(
  symbol: string | null,
  userId: number,
  enabled = true,
  refreshPhases = false,
): DeskSnapshot {
  const [backends, setBackends] = useState<DeskBackends | null>(null);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const [state, setState] = useState<DeskState | null>(null);
  const [positions, setPositions] = useState<DeskPerpPosition[] | null>(null);
  const [transfers, setTransfers] = useState<DeskWalletTransfer[]>([]);
  const [conditionals, setConditionals] = useState<DeskConditionalOrder[]>([]);
  const [paused, setPaused] = useState(false);
  const [warning, setWarning] = useState<string | null>(null);
  const [reconnecting, setReconnecting] = useState(false);
  const stateFailures = useRef(0);
  const loadingRef = useRef({ state: false });
  const pendingRefresh = useRef(false);
  const stateGeneration = useRef(0);
  const connectedRef = useRef(false);
  const wasConnectedRef = useRef(false);
  const stateSequences = useRef<Set<number>>(new Set());
  const patchedSequences = useRef<Map<number, number>>(new Map());
  const seenEvents = useRef<Set<string>>(new Set());
  const refreshTimer = useRef<number | undefined>(undefined);
  const pausedRef = useRef(paused);
  pausedRef.current = paused;

  // Target id: the BFF addresses engines by target id; the terminal picks the
  // target whose id matches the market symbol, falling back to the symbol.
  const target = useMemo(() => {
    if (!symbol) return "";
    const targets = backends?.targets ?? [];
    const match = targets.find((entry) => entry.id === symbol);
    return match ? match.id : symbol;
  }, [symbol, backends]);

  const backendsRef = useRef<DeskBackends | null>(null);
  backendsRef.current = backends;

  const isPerp = useMemo(
    () => (backends?.targets ?? []).some((entry) => entry.id === target && entry.product === "perpetual"),
    [backends, target],
  );
  // Patch the open-order rows from a normalized execution report so a fill or
  // cancel does not require a full `/demo/api/state` read. Any unpatched event
  // still falls back to the snapshot path below.
  const applyOrderReport = useCallback((report: DeskOrderReport) => {
    const sequence = Number(report.i);
    if (!Number.isFinite(sequence) || sequence <= 0) return;
    const previous = report.prev == null ? null : Number(report.prev);
    const now = Date.now();
    patchedSequences.current.set(sequence, now + 5_000);
    if (previous && previous > 0) patchedSequences.current.set(previous, now + 5_000);
    if (patchedSequences.current.size > 200) {
      for (const [seq, until] of patchedSequences.current) {
        if (until <= now) patchedSequences.current.delete(seq);
      }
    }
    setState((current) => (current ? patchDeskStateOrder(current, report) : current));
  }, []);

  // ACCOUNT_UPDATE carries the fresh perp positions after a fill/cancel; patch
  // the positions table and account balance without polling the state route.
  const applyAccountUpdate = useCallback(
    (update: DeskAccountUpdate) => {
      const rows = update.a?.P;
      if (Array.isArray(rows)) {
        setPositions((current) => {
          const byInstrument = new Map<number, DeskPerpPosition>();
          for (const entry of current ?? []) {
            byInstrument.set(entry.position.instrument, entry);
          }
          return rows.map((row) => {
            const instrument = Number(row.i ?? 0);
            const existing = byInstrument.get(instrument);
            return {
              position: {
                user: existing?.position.user ?? userId,
                instrument,
                size: row.pa,
                entry_price: row.ep,
                margin: row.iw,
                realized_pnl: row.pnl ?? existing?.position.realized_pnl ?? "0",
                funding_index: row.fi ?? existing?.position.funding_index ?? "0",
                liquidation_price:
                  row.liq ?? existing?.position.liquidation_price ?? "0",
                state: existing?.position.state ?? "open",
                opened_seq: existing?.position.opened_seq ?? 0,
                updated_seq: existing?.position.updated_seq ?? 0,
              },
              mark: existing?.mark ?? null,
            };
          });
        });
      }
      if (update.acct) {
        const account = update.acct;
        setState((current) =>
          current?.perp
            ? { ...current, perp: { ...current.perp, account } }
            : current,
        );
      }
    },
    [userId],
  );

  // One private socket for the active target carries balances, match events
  // and normalized Binance order/account patches.
  const privateFeed = usePrivateFeed(
    target,
    userId,
    enabled && Boolean(target),
    paused,
    { onOrder: applyOrderReport, onAccount: applyAccountUpdate },
  );

  const applyState = useCallback((next: DeskState) => {
    setState(next);
    if (next.backends) setBackends(next.backends);
    stateFailures.current = 0;
    setReconnecting((current) => (current ? false : current));
    setWarning(null);
  }, []);

  // One authoritative per-user snapshot. It is called on mount, after a write,
  // on a reconnect and when a private event touches one of our orders; not on
  // a timer.
  const refreshState = useCallback(async () => {
    if (document.hidden) return;
    if (loadingRef.current.state) {
      pendingRefresh.current = true;
      return;
    }
    loadingRef.current.state = true;
    const generation = ++stateGeneration.current;
    try {
      const next = await desk.getState(target, 20, userId);
      if (generation !== stateGeneration.current) return;
      applyState(next);
      setPositions(next.perp?.positions ?? null);
      setTransfers(next.perp?.transfers ?? []);
      setConditionals(next.perp?.conditionals ?? []);
    } catch {
      if (generation !== stateGeneration.current) return;
      stateFailures.current += 1;
      if (stateFailures.current >= 3) setReconnecting(true);
      window.setTimeout(() => void refreshState(), 2_000);
    } finally {
      loadingRef.current.state = false;
      if (pendingRefresh.current) {
        pendingRefresh.current = false;
        void refreshState();
      }
    }
  }, [target, userId, applyState]);

  // ---- target catalog: initial read, retry while the BFF is down, slow refresh ----
  // The options and wallet pages disable the state poll, so this is the only
  // target source there. It must not turn a transient BFF restart into a
  // permanently blank page.
  useEffect(() => {
    let cancelled = false;
    let retry: number | undefined;
    let attempt = 0;
    const load = async () => {
      try {
        const next = await loadCatalog();
        if (cancelled) return;
        setBackends(next.backends);
        setCatalogError(null);
        attempt = 0;
      } catch (error) {
        if (cancelled) return;
        // A previously loaded catalog stays usable; only surface the failure
        // when the page has no targets at all.
        if (backendsRef.current) return;
        setCatalogError(error instanceof Error ? error.message : String(error));
        const wait = Math.min(1000 * 2 ** attempt, CATALOG_RETRY_MAX_MS);
        attempt += 1;
        retry = window.setTimeout(() => void load(), wait);
      }
    };
    void load();
    const refresh = window.setInterval(() => void load(), CATALOG_REFRESH_MS);
    return () => {
      cancelled = true;
      if (retry) window.clearTimeout(retry);
      window.clearInterval(refresh);
    };
  }, []);

  // ---- lightweight target phase/revision refresh ----
  // The options view keeps the desk state poll disabled, so this compact
  // endpoint supplies close-only/settling/feed-pending phases without
  // re-reading the ~120 KB exchangeInfo documents or the full desk state.
  const hasCatalog = backends !== null;
  useEffect(() => {
    if (!refreshPhases || !hasCatalog) return;
    let cancelled = false;
    const load = async () => {
      if (document.hidden) return;
      try {
        const snapshot = await desk.getTargetPhases();
        if (cancelled || !snapshot || !Array.isArray(snapshot.targets)) return;
        setBackends((current) => mergeTargetPhases(current, snapshot));
      } catch {
        // Keep the last phase snapshot through a transient BFF restart.
      }
    };
    void load();
    const interval = window.setInterval(() => void load(), TARGET_PHASE_REFRESH_MS);
    const onVisibility = () => {
      if (!document.hidden) void load();
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      cancelled = true;
      window.clearInterval(interval);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [refreshPhases, hasCatalog]);

  // ---- initial snapshot, fallback while disconnected, slow reconcile ----
  useEffect(() => {
    if (!symbol || !enabled) return;
    stateFailures.current = 0;
    setReconnecting(false);
    void refreshState();
    const fallback = window.setInterval(() => {
      if (!connectedRef.current && !pausedRef.current) void refreshState();
    }, STATE_FALLBACK_MS);
    const reconcile = window.setInterval(() => {
      if (!pausedRef.current) void refreshState();
    }, STATE_RECONCILE_MS);
    return () => {
      window.clearInterval(fallback);
      window.clearInterval(reconcile);
    };
  }, [symbol, target, userId, enabled, refreshState]);

  // A reconnect can have missed events; reconcile once.
  useEffect(() => {
    connectedRef.current = privateFeed.connected;
    if (privateFeed.connected && !wasConnectedRef.current) {
      void refreshState();
    }
    wasConnectedRef.current = privateFeed.connected;
  }, [privateFeed.connected, refreshState]);

  // The private event page is the trigger for a per-user state reconciliation.
  // Only events that reference one of this user's open order/stop sequences
  // count, so another user's activity does not cause a read.
  useEffect(() => {
    const events = privateFeed.events;
    if (events.length === 0) {
      seenEvents.current.clear();
      return;
    }
    const known = stateSequences.current;
    let touched = false;
    const now = Date.now();
    for (const event of events) {
      const key = `${event.event_id.log_index}:${event.event_id.ordinal}`;
      if (seenEvents.current.has(key)) continue;
      seenEvents.current.add(key);
      const sequences = [
        event.order_sequence,
        event.counterparty_sequence,
        event.previous_sequence ?? null,
      ].filter((seq): seq is number => seq !== null);
      const knownSequences = sequences.filter((seq) => known.has(seq));
      if (knownSequences.length === 0) continue;
      // A normalized execution report already patched this sequence. Only
      // reconcile through `/demo/api/state` when a touched order was not
      // patched (for example an older BFF that does not emit reports).
      const allPatched = knownSequences.every(
        (seq) => (patchedSequences.current.get(seq) ?? 0) > now,
      );
      if (!allPatched) touched = true;
    }
    if (seenEvents.current.size > 5_000) seenEvents.current.clear();
    if (!touched || refreshTimer.current !== undefined) return;
    refreshTimer.current = window.setTimeout(() => {
      refreshTimer.current = undefined;
      void refreshState();
    }, STATE_EVENT_DEBOUNCE_MS);
  }, [privateFeed.events, refreshState]);

  // Publish the sequences the private event filter should watch.
  useEffect(() => {
    const sequences = new Set<number>();
    for (const entry of state?.orders.items ?? []) {
      sequences.add(entry.order.sequence);
    }
    for (const entry of state?.stops.items ?? []) {
      sequences.add(entry.order.sequence);
    }
    stateSequences.current = sequences;
  }, [state]);

  useEffect(
    () => () => {
      if (refreshTimer.current !== undefined) {
        window.clearTimeout(refreshTimer.current);
        refreshTimer.current = undefined;
      }
    },
    [],
  );

  const afterWrite = useCallback(() => {
    void refreshState();
  }, [refreshState]);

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
    togglePause,
    resetEvents: privateFeed.reset,
    place,
    placeConditional,
    cancelConditional,
    cancelOrder,
    amendOrder,
    walletTransfer,
  };
}
