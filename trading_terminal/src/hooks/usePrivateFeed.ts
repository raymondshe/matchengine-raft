// One private WebSocket for the spot/perp desk: assets + match events.
//
// The BFF multiplexes both feeds on `/api/v1/private/stream`. A target change
// or product switch closes this socket before opening the next one; the
// options listen-key stream is a separate, mutually exclusive private socket.

import { useCallback, useEffect, useRef, useState } from "react";
import { getAssets } from "../lib/desk";
import { normalizeOrderReport } from "../lib/deskPatch";
import {
  closeRequiresCursorResync,
  registerPrivateSocket,
  releasePrivateSocket,
  wasSuperseded,
} from "../lib/socket";
import type {
  DeskAccountUpdate,
  DeskAssets,
  DeskEvent,
  DeskEventId,
  DeskOrderProjection,
  DeskOrderReport,
  DeskPerpState,
} from "../lib/types";

const SOFT_CAP = 5_000;
const PAGE_LIMIT = 500;
const RECONNECT_MIN_MS = 500;
const RECONNECT_MAX_MS = 10_000;
const ASSETS_FALLBACK_MS = 5_000;

type EventId = { log_index: number; ordinal: number };

export interface PrivateFeedState {
  assets: DeskAssets | null;
  events: DeskEvent[];
  cursor: EventId | null;
  connected: boolean;
  warning: string | null;
  /** Increments when the live event tail was trimmed or skipped; callers
   * refresh durable REST state/history instead of waiting for new events. */
  historyVersion: number;
  reset: () => void;
}

export interface DeskStreamSnapshotPayload {
  target?: string;
  user_id?: number;
  stateVersion?: DeskEventId | null;
  orders?: DeskOrderProjection[] | null;
  perp?: DeskPerpState | null;
}

export interface PrivateFeedHandlers {
  onSnapshot?: (snapshot: DeskStreamSnapshotPayload) => void;
  onOrder?: (report: DeskOrderReport) => void;
  onAccount?: (update: DeskAccountUpdate) => void;
}

interface PushedAssets {
  balances?: DeskAssets["balances"];
  schema_version?: number;
  target?: string;
  user_id?: number;
  enforced?: boolean;
  ledger?: boolean;
  source_target?: string;
  spot_balances?: DeskAssets["spot_balances"] | null;
}

interface Frame {
  type?: string;
  e?: string;
  E?: number;
  target?: string;
  user_id?: number;
  // Connect SNAPSHOT carries the initial user-scoped desk state at the top
  // level (assets + own open orders + perp/delivery account).
  assets?: PushedAssets | null;
  stateVersion?: DeskEventId | null;
  orders?: DeskOrderProjection[] | null;
  perp?: DeskPerpState | null;
  data?: PushedAssets & {
    reason?: string;
    // events
    events?: DeskEvent[];
    oldest_event_id?: EventId | null;
    last_event_id?: EventId | null;
    next_after?: EventId | null;
    has_more?: boolean;
  };
  error?: { message?: string };
}

function compareId(a: EventId, b: EventId): number {
  return a.log_index - b.log_index || a.ordinal - b.ordinal;
}

function eventKey(id: EventId): string {
  return `${id.log_index}:${id.ordinal}`;
}

function socketUrl(target: string, userId: number, cursor: EventId | null): string {
  const scheme = window.location.protocol === "https:" ? "wss" : "ws";
  const params = new URLSearchParams({
    target,
    user_id: String(userId),
    limit: String(PAGE_LIMIT),
  });
  if (cursor) {
    params.set("after_log_index", String(cursor.log_index));
    params.set("after_ordinal", String(cursor.ordinal));
  }
  return `${scheme}://${window.location.host}/api/v1/private/stream?${params.toString()}`;
}

export function usePrivateFeed(
  target: string,
  userId: number,
  enabled = true,
  paused = false,
  handlers: PrivateFeedHandlers = {},
): PrivateFeedState {
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;
  const [assets, setAssets] = useState<DeskAssets | null>(null);
  const [events, setEvents] = useState<DeskEvent[]>([]);
  const [cursor, setCursor] = useState<EventId | null>(null);
  const [connected, setConnected] = useState(false);
  const [warning, setWarning] = useState<string | null>(null);
  const [historyVersion, setHistoryVersion] = useState(0);
  const [generation, setGeneration] = useState(0);
  const sessionKey = `${target}:${userId}`;
  const [dataSession, setDataSession] = useState(sessionKey);
  const eventsRef = useRef(new Map<string, DeskEvent>());
  const cursorRef = useRef<EventId | null>(null);

  const reset = useCallback(() => {
    eventsRef.current.clear();
    cursorRef.current = null;
    setEvents([]);
    setCursor(null);
    setWarning(null);
    setGeneration((value) => value + 1);
  }, []);

  // A target/user change is a new desk session; never show the previous
  // target's balances or retained events.
  const sessionRef = useRef(sessionKey);
  useEffect(() => {
    const next = `${target}:${userId}`;
    if (sessionRef.current === next) return;
    sessionRef.current = next;
    eventsRef.current.clear();
    cursorRef.current = null;
    setDataSession(next);
    setAssets(null);
    setEvents([]);
    setCursor(null);
    setWarning(null);
  }, [target, userId]);

  useEffect(() => {
    if (!enabled || !target) {
      setAssets(null);
      setConnected(false);
      return;
    }
    if (paused) return;
    let stopped = false;
    let socket: WebSocket | null = null;
    let retry = 0;
    let timer: number | null = null;

    const clearTimer = () => {
      if (timer !== null) {
        window.clearTimeout(timer);
        timer = null;
      }
    };
    const dropSocket = () => {
      const current = socket;
      socket = null;
      if (current) {
        current.onclose = null;
        current.onerror = null;
        current.onmessage = null;
        releasePrivateSocket(current);
      }
      setConnected(false);
    };
    const schedule = () => {
      if (stopped || document.hidden) return;
      clearTimer();
      const delay = Math.min(RECONNECT_MAX_MS, RECONNECT_MIN_MS * 2 ** retry);
      retry = Math.min(retry + 1, 5);
      timer = window.setTimeout(connect, delay);
    };
    const applyPushedAssets = (pushed: PushedAssets) => {
      setAssets({
        target: pushed.target ?? target,
        user_id: pushed.user_id ?? userId,
        enforced: pushed.enforced ?? true,
        ledger: pushed.ledger ?? true,
        source_target: pushed.source_target ?? target,
        balances: pushed.balances ?? [],
        spot_balances: pushed.spot_balances ?? null,
      });
    };
    const applyFrame = (frame: Frame) => {
      if (frame.e === "executionReport" || frame.e === "ORDER_TRADE_UPDATE") {
        handlersRef.current.onOrder?.(
          normalizeOrderReport(frame as unknown as Record<string, unknown>),
        );
        return;
      }
      if (frame.e === "ACCOUNT_UPDATE") {
        handlersRef.current.onAccount?.(frame as unknown as DeskAccountUpdate);
        return;
      }
      if (frame.e === "SNAPSHOT") {
        if (frame.assets) applyPushedAssets(frame.assets);
        handlersRef.current.onSnapshot?.({
          target: frame.target,
          user_id: frame.user_id,
          stateVersion: frame.stateVersion ?? null,
          orders: frame.orders ?? null,
          perp: frame.perp ?? null,
        });
        return;
      }
      if (frame.type === "error") {
        setWarning(frame.error?.message ?? "private stream error");
        return;
      }
      if (frame.type === "assets" && frame.data) {
        applyPushedAssets(frame.data);
        return;
      }
      if (frame.type === "resync") {
        const reason = frame.data?.reason;
        const next = frame.data?.last_event_id ?? null;
        // A tail resync on a fresh connection must not wipe the recent
        // per-user history the server sends right after it, or events already
        // shown when a second socket attaches. Only a retention trim (or a
        // brand-new session with no events) clears the table.
        const trimmed = reason === "trimmed";
        if (trimmed || !cursorRef.current) {
          eventsRef.current.clear();
          setEvents([]);
        }
        cursorRef.current = next;
        setCursor(next);
        if (trimmed) {
          // The raw engine-event tail is gone, but durable order/fill history
          // lives in PostgreSQL behind the REST history endpoints. Trigger a
          // fresh read instead of leaving the UI waiting for new events.
          setWarning(null);
          setHistoryVersion((value) => value + 1);
        }
        return;
      }
      if (frame.type !== "events" || !frame.data) return;
      const page = frame.data;
      const oldest = page.oldest_event_id ?? null;
      const hadCursor = cursorRef.current;
      if (hadCursor && oldest && compareId(oldest, hadCursor) > 0) {
        eventsRef.current.clear();
        // The cursor jumped to a newer retained floor. Refresh durable REST
        // state/history from PostgreSQL alongside the raw debug tail.
        setWarning(null);
        setHistoryVersion((value) => value + 1);
      }
      for (const event of page.events ?? []) {
        eventsRef.current.set(eventKey(event.event_id), event);
      }
      if (eventsRef.current.size > SOFT_CAP) {
        const excess = eventsRef.current.size - SOFT_CAP;
        const keys = [...eventsRef.current.keys()].slice(0, excess);
        for (const key of keys) eventsRef.current.delete(key);
      }
      const next =
        page.next_after ??
        (page.events && page.events.length > 0
          ? page.events[page.events.length - 1].event_id
          : cursorRef.current);
      cursorRef.current = next;
      setCursor(next);
      setEvents(
        [...eventsRef.current.values()].sort((a, b) =>
          compareId(a.event_id, b.event_id),
        ),
      );
    };
    const connect = () => {
      if (stopped || document.hidden || socket) return;
      clearTimer();
      let next: WebSocket;
      try {
        next = new WebSocket(socketUrl(target, userId, cursorRef.current));
      } catch {
        schedule();
        return;
      }
      socket = next;
      registerPrivateSocket(next);
      next.onopen = () => {
        if (stopped || socket !== next) return;
        retry = 0;
        setConnected(true);
        setWarning(null);
      };
      next.onmessage = (event) => {
        if (stopped || socket !== next) return;
        try {
          applyFrame(JSON.parse(String(event.data)) as Frame);
        } catch {
          // Ignore a malformed frame; the next page replaces it.
        }
      };
      next.onclose = (event) => {
        if (socket !== next) return;
        socket = null;
        setConnected(false);
        if (wasSuperseded(next)) return;
        if (closeRequiresCursorResync(event.code)) {
          // The server dropped this socket as a slow consumer before the
          // cursor-bearing events page arrived. Reconnect from the tail so
          // the same backlog cannot recreate the connection forever.
          cursorRef.current = null;
          setCursor(null);
        }
        schedule();
      };
      next.onerror = () => {
        if (socket === next) next.close();
      };
    };
    const onVisibility = () => {
      if (document.hidden) {
        clearTimer();
        dropSocket();
      } else {
        retry = 0;
        connect();
      }
    };

    document.addEventListener("visibilitychange", onVisibility);
    connect();
    return () => {
      stopped = true;
      document.removeEventListener("visibilitychange", onVisibility);
      clearTimer();
      dropSocket();
    };
  }, [target, userId, enabled, paused, generation]);

  // One slow REST snapshot only after the WebSocket has failed to connect for
  // a short grace period; a normal connect receives the SNAPSHOT frame and
  // never issues this REST read. This is not the old per-second asset poll.
  useEffect(() => {
    if (!enabled || !target || connected) return;
    let cancelled = false;
    let interval: number | undefined;
    const tick = async () => {
      if (document.hidden) return;
      const next = await getAssets(target, userId).catch(() => null);
      if (!cancelled && next) setAssets(next);
    };
    const delay = window.setTimeout(() => {
      if (cancelled) return;
      void tick();
      interval = window.setInterval(tick, ASSETS_FALLBACK_MS);
    }, 1_500);
    return () => {
      cancelled = true;
      window.clearTimeout(delay);
      if (interval !== undefined) window.clearInterval(interval);
    };
  }, [target, userId, enabled, connected]);

  const sameSession = dataSession === sessionKey;
  return {
    assets: sameSession ? assets : null,
    events: sameSession ? events : [],
    cursor: sameSession ? cursor : null,
    connected: sameSession ? connected : false,
    warning: sameSession ? warning : null,
    historyVersion,
    reset,
  };
}
