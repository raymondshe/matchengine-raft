// The terminal keeps one private socket per page and never closes a
// CONNECTING socket until it opens (Chrome otherwise leaves it in CLOSING and
// holds the server connection). These tests pin both contracts with a fake
// WebSocket; no DOM is needed.

import assert from "node:assert/strict";
import test from "node:test";

import {
  PRIVATE_SLOW_CONSUMER_CLOSE_CODE,
  closeAllPrivateSockets,
  closeRequiresCursorResync,
  closeSocket,
  registerPrivateSocket,
  releasePrivateSocket,
} from "../src/lib/socket";

class FakeSocket {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readyState: number;
  closed = 0;
  onopen: (() => void) | null = null;
  private listeners: Array<() => void> = [];

  constructor(readyState = FakeSocket.OPEN) {
    this.readyState = readyState;
  }

  addEventListener(type: string, listener: () => void): void {
    if (type === "close") this.listeners.push(listener);
  }

  close(): void {
    this.closed += 1;
    this.readyState = FakeSocket.CLOSED;
    for (const listener of this.listeners) listener();
  }

  /** Simulate the browser completing a handshake. */
  finishOpen(): void {
    this.readyState = FakeSocket.OPEN;
    this.onopen?.();
  }
}

(globalThis as unknown as { WebSocket: typeof FakeSocket }).WebSocket = FakeSocket;

test("a new private socket closes the previous one", () => {
  const first = new FakeSocket();
  const second = new FakeSocket();
  registerPrivateSocket(first as unknown as WebSocket);
  registerPrivateSocket(second as unknown as WebSocket);
  assert.equal(first.closed, 1);
  assert.equal(second.closed, 0);
  releasePrivateSocket(second as unknown as WebSocket);
  assert.equal(second.closed, 1);
});

test("release only closes the socket it owns", () => {
  const stale = new FakeSocket();
  const current = new FakeSocket();
  registerPrivateSocket(current as unknown as WebSocket);
  releasePrivateSocket(stale as unknown as WebSocket);
  assert.equal(stale.closed, 1);
  assert.equal(current.closed, 0);
  closeAllPrivateSockets();
  assert.equal(current.closed, 1);
});

test("closeSocket defers a CONNECTING close until open", () => {
  const socket = new FakeSocket(FakeSocket.CONNECTING);
  closeSocket(socket as unknown as WebSocket);
  assert.equal(socket.closed, 0, "must not close during the handshake");
  socket.finishOpen();
  assert.equal(socket.closed, 1, "closes once the handshake completes");
});

test("closeSocket closes an open socket immediately", () => {
  const socket = new FakeSocket();
  closeSocket(socket as unknown as WebSocket);
  assert.equal(socket.closed, 1);
});

test("slow-consumer close requires a tail cursor resync", () => {
  assert.equal(closeRequiresCursorResync(PRIVATE_SLOW_CONSUMER_CLOSE_CODE), true);
  assert.equal(closeRequiresCursorResync(1000), false);
  assert.equal(closeRequiresCursorResync(1012), false);
});
