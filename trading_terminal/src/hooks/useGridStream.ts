// Live grid refresh trigger over the existing private desk stream.
//
// Dedicated GRID_SNAPSHOT/GRID_UPDATE/GRID_ALERT frames are #69d; until they
// land the grid workspace listens to the same private socket as the desk and
// coalesces order/asset/resync frames into a REST re-read. It holds the page's
// single private socket while the Grid view is active.

import { useEffect, useRef, useState } from "react";
import { gridLiveFrameAction } from "../lib/grid";
import {
  closeRequiresCursorResync,
  registerPrivateSocket,
  releasePrivateSocket,
  wasSuperseded,
} from "../lib/socket";

const RECONNECT_MIN_MS = 500;
const RECONNECT_MAX_MS = 10_000;

export function useGridStream(
  target: string,
  userId: number,
  enabled: boolean,
  onRefresh: () => void,
): { connected: boolean } {
  const [connected, setConnected] = useState(false);
  const refreshRef = useRef(onRefresh);
  refreshRef.current = onRefresh;

  useEffect(() => {
    if (!enabled || !target) {
      setConnected(false);
      return;
    }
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
      const delay = Math.min(RECONNECT_MAX_MS, RECONNECT_MIN_MS * 2 ** retry);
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
        });
        next = new WebSocket(`${scheme}://${window.location.host}/api/v1/private/stream?${params.toString()}`);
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
      };
      next.onmessage = (event) => {
        if (stopped || socket !== next) return;
        let frame: unknown;
        try {
          frame = JSON.parse(String(event.data));
        } catch {
          return;
        }
        if (gridLiveFrameAction(frame) === "refresh") refreshRef.current();
      };
      next.onclose = (event) => {
        if (socket !== next) return;
        socket = null;
        setConnected(false);
        if (wasSuperseded(next)) return;
        if (closeRequiresCursorResync(event.code)) {
          // The next connection starts from a fresh SNAPSHOT; no cursor is
          // stored by this lightweight trigger.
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
    };
  }, [target, userId, enabled]);

  return { connected };
}
