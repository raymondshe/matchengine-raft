// Private per-user asset balance push socket.
//
// The BFF sends one `{type:"assets", data:...}` frame on connect and then only
// when the balances change. REST `/demo/api/assets` remains the fallback while
// the socket is disconnected (or for a very old BFF without the route).

import { useEffect, useState } from "react";
import { registerPrivateSocket, releasePrivateSocket, wasSuperseded } from "../lib/socket";
import type { DeskAssets } from "../lib/types";

const RECONNECT_MIN_MS = 500;
const RECONNECT_MAX_MS = 10_000;

export interface PrivateAssetsState {
  assets: DeskAssets | null;
  connected: boolean;
  /** A handshake is in flight; callers should not start a REST fallback yet. */
  connecting: boolean;
  error: string | null;
}

function socketUrl(target: string, userId: number): string {
  const scheme = window.location.protocol === "https:" ? "wss" : "ws";
  const params = new URLSearchParams({ target, user_id: String(userId) });
  return `${scheme}://${window.location.host}/demo/api/private/assets?${params.toString()}`;
}

export function usePrivateAssets(
  target: string,
  userId: number,
  enabled = true,
): PrivateAssetsState {
  const [assets, setAssets] = useState<DeskAssets | null>(null);
  const [connected, setConnected] = useState(false);
  // Assume a handshake is pending on the first render so the caller does not
  // fire a duplicate REST snapshot before the socket's first frame.
  const [connecting, setConnecting] = useState(enabled && Boolean(target) && userId >= 0);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!enabled || !target || userId < 0) {
      setAssets(null);
      setConnected(false);
      setConnecting(false);
      setError(null);
      return;
    }
    setAssets(null);
    setConnected(false);
    setConnecting(true);
    setError(null);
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
      setConnecting(false);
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
      setConnecting(true);
      let next: WebSocket;
      try {
        next = new WebSocket(socketUrl(target, userId));
      } catch {
        setConnecting(false);
        schedule();
        return;
      }
      socket = next;
      registerPrivateSocket(next);
      next.onopen = () => {
        if (stopped || socket !== next) return;
        retry = 0;
        setConnecting(false);
        setConnected(true);
        setError(null);
      };
      next.onmessage = (event) => {
        if (stopped || socket !== next) return;
        try {
          const frame = JSON.parse(String(event.data)) as {
            type?: string;
            data?: DeskAssets;
            error?: { message?: string };
          };
          if (frame.type === "assets" && frame.data) {
            setAssets(frame.data);
            setError(null);
          } else if (frame.type === "error") {
            setError(frame.error?.message ?? "private assets error");
          }
        } catch {
          // A malformed frame is ignored; the next valid frame replaces it.
        }
      };
      next.onclose = () => {
        if (socket !== next) return;
        socket = null;
        setConnecting(false);
        setConnected(false);
        if (!wasSuperseded(next)) schedule();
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
  }, [target, userId, enabled]);

  return { assets, connected, connecting, error };
}
