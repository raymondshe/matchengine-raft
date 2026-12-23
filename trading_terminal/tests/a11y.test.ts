// Keyboard/accessibility navigation helpers. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  chainNextCell,
  chainShortcutAction,
  directionWord,
  moveTabFocus,
  nextTabIndex,
} from "../src/lib/a11y";
import {
  notificationAnnouncement,
  notificationFromOrderReport,
} from "../src/lib/notifications";
import type { DeskOrderReport } from "../src/lib/types";

function report(overrides: Partial<DeskOrderReport> = {}): DeskOrderReport {
  return {
    e: "ORDER_TRADE_UPDATE",
    E: 1,
    T: 1,
    s: "BTCUSDT",
    c: "client-1",
    S: "BUY",
    o: "LIMIT",
    f: "GTC",
    q: "1",
    p: "45000",
    x: "TRADE",
    X: "FILLED",
    i: 12,
    l: "1",
    z: "1",
    L: "45000",
    n: "0",
    N: "",
    t: 1,
    O: 1,
    Z: "45000",
    Q: "45000",
    m: false,
    R: false,
    ...overrides,
  };
}

test("tablist roving focus wraps, supports Home/End and respects orientation", () => {
  assert.equal(nextTabIndex("ArrowRight", 2, 3), 0);
  assert.equal(nextTabIndex("ArrowLeft", 0, 3), 2);
  assert.equal(nextTabIndex("Home", 2, 3), 0);
  assert.equal(nextTabIndex("End", 0, 3), 2);
  assert.equal(nextTabIndex("ArrowDown", 1, 3), null);
  assert.equal(nextTabIndex("ArrowRight", 1, 3, "vertical"), null);
  assert.equal(nextTabIndex("ArrowDown", 2, 3, "vertical"), 0);
  assert.equal(nextTabIndex("ArrowUp", 0, 3, "vertical"), 2);
  assert.equal(nextTabIndex("ArrowRight", 0, 0), null);
});

test("moveTabFocus resolves the tablist from a tab button and focuses the target tab", () => {
  const focused: number[] = [];
  const tabs = [{ focus: () => focused.push(0) }, { focus: () => focused.push(1) }];
  const tablist = {
    querySelectorAll: (selector: string) =>
      selector === '[role="tab"]' ? tabs : [],
  };
  const button = {
    closest: (selector: string) => (selector === '[role="tablist"]' ? tablist : null),
  };
  let activated = -1;
  let prevented = false;
  const moved = moveTabFocus(
    {
      key: "ArrowLeft",
      preventDefault: () => {
        prevented = true;
      },
      currentTarget: button as unknown as EventTarget,
    },
    0,
    2,
    (index) => {
      activated = index;
    },
  );
  assert.equal(moved, true);
  assert.equal(prevented, true);
  assert.equal(activated, 1);
  assert.deepEqual(focused, [1]);
});

test("option chain grid arrows move between calls and puts and skip unavailable cells", () => {
  // Rows: [call ask, call bid, put bid, put ask]. Row 0 has only call ask;
  // row 1 has both calls and put ask; row 2 has put bid + put ask.
  const grid = [
    [true, false, false, false],
    [true, true, false, true],
    [false, false, true, true],
  ];
  assert.deepEqual(chainNextCell(grid, { row: 1, col: 1 }, "ArrowRight"), {
    row: 1,
    col: 3,
  });
  assert.deepEqual(chainNextCell(grid, { row: 1, col: 3 }, "ArrowLeft"), {
    row: 1,
    col: 1,
  });
  assert.deepEqual(chainNextCell(grid, { row: 0, col: 0 }, "ArrowRight"), null);
  assert.deepEqual(chainNextCell(grid, { row: 0, col: 0 }, "ArrowDown"), {
    row: 1,
    col: 0,
  });
  assert.deepEqual(chainNextCell(grid, { row: 1, col: 3 }, "ArrowDown"), {
    row: 2,
    col: 3,
  });
  assert.deepEqual(chainNextCell(grid, { row: 2, col: 2 }, "ArrowUp"), null);
  assert.deepEqual(chainNextCell(grid, { row: 1, col: 0 }, "End"), {
    row: 1,
    col: 3,
  });
  assert.deepEqual(chainNextCell(grid, { row: 1, col: 3 }, "Home"), {
    row: 1,
    col: 0,
  });
  assert.deepEqual(chainNextCell(grid, { row: 1, col: 2 }, "ArrowDown"), {
    row: 2,
    col: 2,
  });
  assert.equal(chainNextCell([], { row: 0, col: 0 }, "ArrowRight"), null);
});

test("chain shortcuts cover both rights and buy/sell case-insensitively", () => {
  assert.equal(chainShortcutAction("c"), "call");
  assert.equal(chainShortcutAction("C"), "call");
  assert.equal(chainShortcutAction("p"), "put");
  assert.equal(chainShortcutAction("b"), "buy");
  assert.equal(chainShortcutAction("S"), "sell");
  assert.equal(chainShortcutAction("Enter"), null);
  assert.equal(directionWord(10, 11), "Up");
  assert.equal(directionWord(10, 9), "Down");
  assert.equal(directionWord(10, 10), "Flat");
});

test("fills, partial fills, cancels, rejects and expiries produce live announcements", () => {
  const fill = notificationFromOrderReport(report(), "BTC/USDT");
  assert.ok(fill);
  assert.match(notificationAnnouncement(fill!) ?? "", /Order filled: Buy 1 BTC\/USDT at 45000/);

  const partial = notificationFromOrderReport(
    report({ X: "PARTIALLY_FILLED", l: "0.4" }),
    "BTC/USDT",
  );
  assert.ok(partial);
  assert.match(notificationAnnouncement(partial!) ?? "", /Order partially filled/);

  const canceled = notificationFromOrderReport(
    report({ x: "CANCELED", X: "CANCELED", r: "self_trade_prevented", l: "0" }),
    "BTC/USDT",
  );
  assert.ok(canceled);
  assert.match(notificationAnnouncement(canceled!) ?? "", /Order cancelled/);

  const rejected = notificationFromOrderReport(
    report({ x: "REJECTED", X: "REJECTED", r: "fok_unfillable" }),
    "BTC/USDT",
  );
  assert.ok(rejected);
  assert.match(notificationAnnouncement(rejected!) ?? "", /Order rejected/);

  const expired = notificationFromOrderReport(
    report({ x: "EXPIRED", X: "EXPIRED" }),
    "BTC/USDT",
  );
  assert.ok(expired);
  assert.match(notificationAnnouncement(expired!) ?? "", /Order expired/);

  const amended = notificationFromOrderReport(
    report({ x: "REPLACED", X: "NEW", p: "45001" }),
    "BTC/USDT",
  );
  assert.ok(amended);
  assert.equal(notificationAnnouncement(amended!), null);
});
