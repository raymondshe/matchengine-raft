/**
 * WebSocket lifecycle helpers shared by the terminal feeds.
 *
 * `closeSocket` avoids leaving a socket that never finished its handshake in
 * Chrome's CONNECTING→CLOSING limbo (which can hold the server connection until
 * a timeout). `registerPrivateSocket` additionally enforces the terminal's
 * "one private socket at a time" contract at process level: a new desk, wallet
 * or options socket closes the previous one even if a component cleanup was
 * missed, so product/tab churn cannot accumulate private connections.
 */

let privateSocket: WebSocket | null = null;
const superseded = new WeakSet<WebSocket>();

/** Diagnostics: `data-private-sockets` is 1 while a private socket is open. */
function publishCount(): void {
  if (typeof document === "undefined") return;
  document.documentElement.dataset.privateSockets = privateSocket ? "1" : "0";
}

export function closeSocket(ws: WebSocket | null): void {
  if (!ws) return;
  if (ws.readyState === WebSocket.CONNECTING) {
    ws.onopen = () => {
      try {
        ws.close(1000, "client disconnect");
      } catch {
        // The handshake already failed.
      }
    };
    return;
  }
  try {
    ws.close(1000, "client disconnect");
  } catch {
    // already closing
  }
}

/** Make `ws` the page's only private socket. */
export function registerPrivateSocket(ws: WebSocket): void {
  const previous = privateSocket;
  privateSocket = ws;
  publishCount();
  if (previous && previous !== ws) {
    // A product/view handover owns the private channel from now on. Mark the
    // old socket so its hook does not treat the close as a transport failure
    // and reconnect, which would make the two categories fight.
    superseded.add(previous);
    closeSocket(previous);
  }
  ws.addEventListener(
    "close",
    () => {
      if (privateSocket === ws) {
        privateSocket = null;
        publishCount();
      }
    },
    { once: true },
  );
}

/** Close `ws` if it is still the registered private socket. */
export function releasePrivateSocket(ws: WebSocket | null): void {
  if (!ws) return;
  if (privateSocket === ws) {
    privateSocket = null;
    publishCount();
  }
  closeSocket(ws);
}

/** True when another private socket replaced this one on purpose. */
export function wasSuperseded(ws: WebSocket): boolean {
  return superseded.has(ws);
}

export function closeAllPrivateSockets(): void {
  const current = privateSocket;
  privateSocket = null;
  publishCount();
  closeSocket(current);
}

/** BFF close code when a private socket's outbound frame queue overflowed. */
export const PRIVATE_SLOW_CONSUMER_CLOSE_CODE = 1013;

/**
 * A slow-consumer close can happen before the cursor-bearing `events` page is
 * delivered. Replaying the same old cursor on reconnect would trigger the same
 * backlog forever, so the client must reconnect from the retained tail instead.
 */
export function closeRequiresCursorResync(code: number): boolean {
  return code === PRIVATE_SLOW_CONSUMER_CLOSE_CODE;
}

if (typeof window !== "undefined") {
  // A hidden or unloading tab must not keep a private socket; this is a
  // last-resort net for a missed hook cleanup.
  window.addEventListener("pagehide", closeAllPrivateSockets);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) closeAllPrivateSockets();
  });
}
