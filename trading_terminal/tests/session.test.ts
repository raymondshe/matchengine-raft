// Desk session/isolation guard tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  SessionRequestGate,
  applyViewToSearch,
  deskSessionKey,
  resolveInitialView,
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

test("leaving options strips options-only query parameters", () => {
  const optionsSearch =
    "?view=options&underlying=QQQ&expiry=1798156800000&contract=19&tab=chart&debug=1";
  const spot = new URLSearchParams(applyViewToSearch(optionsSearch, "spot"));
  assert.equal(spot.get("view"), "spot");
  assert.equal(spot.get("debug"), "1");
  for (const key of ["underlying", "expiry", "contract", "tab"]) {
    assert.equal(spot.has(key), false, key);
  }
  const wallet = new URLSearchParams(applyViewToSearch(optionsSearch, "wallet"));
  assert.equal(wallet.get("view"), "wallet");
  assert.equal(wallet.has("underlying"), false);
  assert.equal(wallet.has("contract"), false);
  // Options keeps its deep-link/filter parameters while it is active.
  const options = new URLSearchParams(applyViewToSearch(optionsSearch, "options"));
  assert.equal(options.get("view"), "options");
  assert.equal(options.get("underlying"), "QQQ");
  assert.equal(options.get("contract"), "19");
  assert.equal(options.get("tab"), "chart");
});

test("URL session query mirrors the active user id and replaces stale values", () => {
  const grid = new URLSearchParams(
    applyViewToSearch("?view=grid&user_id=1&debug=1", "grid", 1000),
  );
  assert.equal(grid.get("view"), "grid");
  assert.equal(grid.get("user_id"), "1000");
  assert.equal(grid.get("debug"), "1");

  const changed = new URLSearchParams(
    applyViewToSearch("?view=spot&user_id=1000", "spot", 12.9),
  );
  assert.equal(changed.get("user_id"), "12");

  const invalid = new URLSearchParams(applyViewToSearch("", "wallet", Number.NaN));
  assert.equal(invalid.get("user_id"), "0");

  const withoutUser = new URLSearchParams(applyViewToSearch("?view=grid&user_id=7", "grid"));
  assert.equal(withoutUser.get("user_id"), "7");
});

test("initial view prefers an explicit query over pathname and persisted view", () => {
  assert.equal(resolveInitialView("?view=spot", "/options", "options"), "spot");
  assert.equal(resolveInitialView("?view=wallet", "/", "spot"), "wallet");
  assert.equal(resolveInitialView("", "/options", "spot"), "options");
  assert.equal(
    resolveInitialView("?underlying=QQQ&contract=19", "/", "spot"),
    "options",
  );
  assert.equal(resolveInitialView("", "/", "perp"), "perp");
  assert.equal(resolveInitialView("?view=delivery", "/", "spot"), "delivery");
  assert.equal(resolveInitialView("", "/", "delivery"), "delivery");
  assert.equal(resolveInitialView("", "/", null), "spot");
});
