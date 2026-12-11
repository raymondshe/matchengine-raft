// Options private user-data socket. The BFF writes the listen key, validates
// it on the WebSocket handshake, and pushes ORDER_TRADE_UPDATE /
// ACCOUNT_UPDATE / BALANCE_POSITION_UPDATE frames after the ledger applies the
// command. The existing 1 s REST polls stay as the fallback and resync path;
// this hook asks them to refresh immediately when a push arrives.

import { useEffect, useRef, useState } from "react";

export interface OptionsPrivateStreamState {
  connected: boolean;
  revision: number;
  lastSeq: number;
}

interface ListenKeyResponse {
  listenKey?: string;
}

export function useOptionsPrivateStream(
  userId: number,
  enabled: boolean,
): OptionsPrivateStreamState {
  const [connected, setConnected] = useState(false);
  const [revision, setRevision] = useState(0);
  const [lastSeq, setLastSeq] = useState(0);
  const keepalive = useRef<number | undefined>(undefined);
  const disposed = useRef(false);

  useEffect(() => {
    disposed.current = false;
    if (!enabled || userId <= 0 || typeof window === "undefined") {
      setConnected(false);
      return;
    }
    let socket: WebSocket | null = null;
    let bumpTimer: number | undefined;
    let reconnectTimer: number | undefined;

    const bump = () => {
      if (bumpTimer !== undefined) return;
      bumpTimer = window.setTimeout(() => {
        bumpTimer = undefined;
        setRevision((value) => value + 1);
      }, 60);
    };

    const createKey = async (): Promise<string | null> => {
      try {
        const response = await fetch("/options/v1/private/listen-key", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ userId }),
        });
        if (!response.ok) return null;
        const body = (await response.json()) as ListenKeyResponse;
        return body.listenKey?.trim() || null;
      } catch {
        return null;
      }
    };

    const scheduleReconnect = () => {
      if (disposed.current || reconnectTimer !== undefined) return;
      reconnectTimer = window.setTimeout(() => {
        reconnectTimer = undefined;
        void connect();
      }, 2_000);
    };

    const connect = async () => {
      if (disposed.current) return;
      const key = await createKey();
      if (!key || disposed.current) {
        scheduleReconnect();
        return;
      }
      const scheme = window.location.protocol === "https:" ? "wss" : "ws";
      socket = new WebSocket(
        `${scheme}://${window.location.host}/private/stream?listenKey=${encodeURIComponent(key)}`,
      );
      socket.onopen = () => {
        setConnected(true);
        bump();
      };
      socket.onmessage = (event) => {
        try {
          const frame = JSON.parse(String(event.data)) as {
            e?: string;
            seq?: number;
          };
          if (typeof frame.seq === "number") setLastSeq(frame.seq);
          if (frame.e === "listenKeyExpired") {
            socket?.close();
            return;
          }
          bump();
        } catch {
          // A malformed frame cannot update the UI; the poll fallback remains.
        }
      };
      socket.onerror = () => socket?.close();
      socket.onclose = () => {
        setConnected(false);
        socket = null;
        scheduleReconnect();
      };
      if (keepalive.current !== undefined) window.clearInterval(keepalive.current);
      keepalive.current = window.setInterval(() => {
        void fetch(`/options/v1/private/listen-key?userId=${userId}`, {
          method: "PUT",
        }).catch(() => undefined);
      }, 20 * 60 * 1_000);
    };

    void connect();

    return () => {
      disposed.current = true;
      if (bumpTimer !== undefined) window.clearTimeout(bumpTimer);
      if (reconnectTimer !== undefined) window.clearTimeout(reconnectTimer);
      if (keepalive.current !== undefined) window.clearInterval(keepalive.current);
      keepalive.current = undefined;
      socket?.close();
      socket = null;
      setConnected(false);
    };
  }, [userId, enabled]);

  return { connected, revision, lastSeq };
}
