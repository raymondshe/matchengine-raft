// Dedicated grid projection over the existing private desk stream.
//
// The BFF emits GRID_SNAPSHOT on connect/resync and cursor-bearing
// GRID_UPDATE/GRID_ALERT frames after ledger changes. The hook holds the page's
// single private socket, resumes with afterSeq after a reconnect and leaves
// scoped REST reads for detail panels and writes.

import { useEffect, useRef, useState } from "react";
import type {
  GridStreamAlert,
  GridStreamSnapshot,
  GridStreamUpdate,
} from "../lib/grid";
import {
  closeRequiresCursorResync,
  registerPrivateSocket,
  releasePrivateSocket,
  wasSuperseded,
} from "../lib/socket";

const RECONNECT_MIN_MS = 500;
const RECONNECT_MAX_MS = 10_000;
const GRID_REPLAY_LIMIT = 500;

export interface GridStreamHandlers {
  onSnapshot?: (snapshot: GridStreamSnapshot) => void;
  onUpdate?: (update: GridStreamUpdate) => void;
  onAlert?: (alert: GridStreamAlert) => void;
  onResync?: (reason: string) => void;
}

export function useGridStream(
  target: string,
  userId: number,
  enabled: boolean,
  handlers: GridStreamHandlers = {},
): { connected: boolean; ready: boolean } {
  const [connected, setConnected] = useState(false);
  const [ready, setReady] = useState(false);
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;
  const cursorRef = useRef<number | null>(null);

  useEffect(() => {
    setConnected(false);
    setReady(false);
    cursorRef.current = null;
    if (!enabled || !target) return;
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
    const drop = () => {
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
      const delay = Math.min(
        RECONNECT_MAX_MS,
        RECONNECT_MIN_MS * 2 ** retry,
      );
      retry = Math.min(retry + 1, 5);
      timer = window.setTimeout(connect, delay);
    };
    const connect = () => {
      if (stopped || document.hidden || socket) return;
      clearTimer();
      let next: WebSocket;
      try {
        const scheme = window.location.protocol === "https:" ? "wss" : "ws";
        const params = new URLSearchParams({
          target,
          user_id: String(userId),
          limit: "1",
          grid: "1",
          grid_limit: String(GRID_REPLAY_LIMIT),
        });
        if (cursorRef.current !== null) {
          params.set("afterSeq", String(cursorRef.current));
        }
        next = new WebSocket(
          `${scheme}://${window.location.host}/api/v1/private/stream?${params.toString()}`,
        );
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
        // A caught-up resume with a valid cursor gets no replay frames at
        // all, so an open connection with a cursor is already live. The
        // server still clears this via resync if the cursor is unusable.
        if (cursorRef.current !== null) setReady(true);
      };
      next.onmessage = (event) => {
        if (stopped || socket !== next) return;
        let frame: Record<string, unknown>;
        try {
          frame = JSON.parse(String(event.data)) as Record<string, unknown>;
        } catch {
          return;
        }
        const eventName = typeof frame.e === "string" ? frame.e : "";
        if (eventName === "GRID_SNAPSHOT") {
          const snapshot = frame as unknown as GridStreamSnapshot;
          cursorRef.current = snapshot.cursor;
          setReady(true);
          handlersRef.current.onSnapshot?.(snapshot);
          return;
        }
        if (eventName === "GRID_UPDATE") {
          const update = frame as unknown as GridStreamUpdate;
          if (
            cursorRef.current !== null &&
            update.cursor <= cursorRef.current
          ) {
            return;
          }
          cursorRef.current = update.cursor;
          setReady(true);
          handlersRef.current.onUpdate?.(update);
          return;
        }
        if (eventName === "GRID_ALERT") {
          const alert = frame as unknown as GridStreamAlert;
          if (
            cursorRef.current !== null &&
            alert.cursor <= cursorRef.current
          ) {
            return;
          }
          cursorRef.current = alert.cursor;
          setReady(true);
          handlersRef.current.onAlert?.(alert);
          return;
        }
        if (frame.type === "resync") {
          const data = (frame.data ?? {}) as Record<string, unknown>;
          const reason = typeof data.reason === "string" ? data.reason : "";
          if (reason === "grid_trimmed" || reason === "grid_gap") {
            // A fresh GRID_SNAPSHOT follows on the same socket. Drop the
            // cursor so a disconnect before it cannot skip that snapshot.
            cursorRef.current = null;
            setReady(false);
            handlersRef.current.onResync?.(reason);
          }
        }
      };
      next.onclose = (event) => {
        if (socket !== next) return;
        socket = null;
        setConnected(false);
        setReady(false);
        if (wasSuperseded(next)) return;
        if (closeRequiresCursorResync(event.code)) {
          cursorRef.current = null;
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
        drop();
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
      drop();
      setReady(false);
    };
  }, [target, userId, enabled]);

  return { connected, ready };
}
