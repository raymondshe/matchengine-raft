// Options private user-data socket. The BFF writes the listen key, validates
// it on the WebSocket handshake, and pushes a full SNAPSHOT once on connect.
// Afterwards only changed overview sections arrive as OVERVIEW_PATCH frames,
// so a fill or cancel does not resend every order and position.

import { useEffect, useState } from "react";
import { applyOverviewPatch } from "../lib/options";
import type { OptionOverview, OptionOverviewPatch } from "../lib/options";
import { registerPrivateSocket, releasePrivateSocket, wasSuperseded } from "../lib/socket";

export interface OptionsPrivateStreamState {
  connected: boolean;
  revision: number;
  lastSeq: number;
  /** Full ledger-wide snapshot pushed by the BFF on connect and on change. */
  snapshot: OptionOverview | null;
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
  const [snapshot, setSnapshot] = useState<OptionOverview | null>(null);

  useEffect(() => {
    if (!enabled || userId <= 0 || typeof window === "undefined") {
      setConnected(false);
      return;
    }
    // Every effect run owns its socket and timers. A stale listen-key fetch
    // from a released run must never open a second socket after re-claiming.
    let cancelled = false;
    let socket: WebSocket | null = null;
    let connecting = false;
    let bumpTimer: number | undefined;
    let reconnectTimer: number | undefined;
    let keepaliveTimer: number | undefined;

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
      if (cancelled || document.hidden || reconnectTimer !== undefined) return;
      reconnectTimer = window.setTimeout(() => {
        reconnectTimer = undefined;
        void connect();
      }, 2_000);
    };

    const connect = async () => {
      if (cancelled || connecting || socket || document.hidden) return;
      connecting = true;
      const key = await createKey();
      if (!key) {
        connecting = false;
        scheduleReconnect();
        return;
      }
      if (cancelled) {
        connecting = false;
        return;
      }
      const scheme = window.location.protocol === "https:" ? "wss" : "ws";
      const next = new WebSocket(
        `${scheme}://${window.location.host}/private/stream?listenKey=${encodeURIComponent(key)}`,
      );
      socket = next;
      registerPrivateSocket(next);
      connecting = false;
      next.onopen = () => {
        if (cancelled || socket !== next) return;
        setConnected(true);
        bump();
      };
      next.onmessage = (event) => {
        if (cancelled || socket !== next) return;
        try {
          const frame = JSON.parse(String(event.data)) as OptionOverview & {
            e?: string;
            E?: number;
            seq?: number;
          };
          if (typeof frame.seq === "number") setLastSeq(frame.seq);
          if (frame.e === "listenKeyExpired") {
            next.close();
            return;
          }
          if (frame.e === "SNAPSHOT") {
            setSnapshot(frame);
          } else if (frame.e === "OVERVIEW_PATCH") {
            setSnapshot((current) =>
              current
                ? applyOverviewPatch(current, frame as unknown as OptionOverviewPatch)
                : current,
            );
          }
          bump();
        } catch {
          // A malformed frame cannot update the UI; the poll fallback remains.
        }
      };
      next.onerror = () => {
        if (socket === next) next.close();
      };
      next.onclose = () => {
        if (socket !== next) return;
        socket = null;
        setConnected(false);
        if (!wasSuperseded(next)) scheduleReconnect();
      };
      if (keepaliveTimer !== undefined) window.clearInterval(keepaliveTimer);
      keepaliveTimer = window.setInterval(() => {
        void fetch(`/options/v1/private/listen-key?userId=${userId}`, {
          method: "PUT",
        }).catch(() => undefined);
      }, 20 * 60 * 1_000);
    };

    void connect();

    return () => {
      cancelled = true;
      connecting = false;
      if (bumpTimer !== undefined) window.clearTimeout(bumpTimer);
      if (reconnectTimer !== undefined) window.clearTimeout(reconnectTimer);
      if (keepaliveTimer !== undefined) window.clearInterval(keepaliveTimer);
      keepaliveTimer = undefined;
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
  }, [userId, enabled]);

  return { connected, revision, lastSeq, snapshot };
}
