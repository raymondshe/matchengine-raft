// Desk session/isolation guard tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  SessionRequestGate,
  deskSessionKey,
  sessionValue,
} from "../src/lib/session";
import type { DeskState } from "../src/lib/types";

test("a session key changes with both target and user", () => {
  assert.notEqual(deskSessionKey("gbpusd", 1), deskSessionKey("btcusdt-perp", 1));
  assert.notEqual(deskSessionKey("gbpusd", 1), deskSessionKey("gbpusd", 2));
  assert.equal(deskSessionKey("gbpusd", 1), deskSessionKey("gbpusd", 1));
});

test("in-flight user 1 response is dropped after switching to user 2", async () => {
  const gate = new SessionRequestGate();
  const user1 = gate.begin("btcusdt-perp", 1);
  const user2 = gate.begin("btcusdt-perp", 2);
  // Resolve user 1 after user 2 has started: the stale response is rejected.
  assert.equal(gate.isCurrent(user1), false);
  assert.equal(gate.isCurrent(user2), true);
  assert.equal(gate.currentKey(), deskSessionKey("btcusdt-perp", 2));

  const user1Again = gate.begin("btcusdt-perp", 1);
  assert.equal(gate.isCurrent(user2), false);
  assert.equal(gate.isCurrent(user1Again), true);
});

test("a queued refresh invalidates an earlier response for the same session", () => {
  const gate = new SessionRequestGate();
  const first = gate.begin("gbpusd", 2);
  const second = gate.begin("gbpusd", 2);
  assert.equal(gate.isCurrent(first), false);
  assert.equal(gate.isCurrent(second), true);
});

test("sessionValue hides a cached snapshot as soon as the key changes", () => {
  const state = { node: { id: 1 } } as unknown as DeskState;
  const cached = { key: deskSessionKey("gbpusd", 1), value: state };
  assert.equal(sessionValue(cached, deskSessionKey("gbpusd", 1)), state);
  assert.equal(sessionValue(cached, deskSessionKey("gbpusd", 2)), null);
  assert.equal(sessionValue(cached, deskSessionKey("btcusdt-perp", 1)), null);
});
