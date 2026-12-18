// Options history pagination/metadata tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  OPTION_HISTORY_MAX_PAGES,
  OPTION_HISTORY_MAX_ROWS,
  OPTION_HISTORY_PAGE_LIMIT,
  OPTION_HISTORY_RECENT_LIMIT,
  boundOptionHistoryRecent,
  initialOptionHistoryViewState,
  mergeBoundedOptionHistory,
  mergeOptionHistoryPage,
  mergeOptionOrderHistory,
  nextOptionHistoryLimit,
  optionHistoryStatusText,
  optionHistoryTabCount,
  type OptionOrderHistoryPageLike,
} from "../src/lib/optionsHistory";
import {
  fetchOptionOrderHistoryPage,
  getOptionContracts,
  type OptionOrderView,
} from "../src/lib/options";
import {
  historicalOptionContractRecord,
  historicalOptionContracts,
} from "../src/lib/historicalOptions";

function orderView(
  id: string,
  contract: number,
  createdSeq: number,
  state = "Filled",
): OptionOrderView {
  return {
    order: {
      id,
      client_key: `key-${id}`,
      user: 7,
      contract,
      side: "Buy",
      price: "1",
      volume: "1",
      filled_volume: "1",
      reduce_only: false,
      margin_mode: "Standard",
      requested_leverage: 1,
      risk_epoch: 0,
      im_per_contract: "0",
      mm_per_contract: "0",
      max_initial_margin: "0",
      hold_amount: "0",
      state,
      cancel_pending: false,
      engine_id: 1,
      engine_sequence: createdSeq,
      created_seq: createdSeq,
      updated_seq: createdSeq,
    },
    submit: "done",
    cancel: null,
    amend: null,
  };
}

function page(
  ids: Array<[string, number, number]>,
  nextBefore: string | null,
  hasMore: boolean,
): OptionOrderHistoryPageLike {
  return {
    orders: ids.map(([id, contract, seq]) => orderView(id, contract, seq)),
    nextBefore,
    hasMore,
  };
}

const oldContract = 685_209_127;

test("history pagination is bounded per page and appends only on demand", () => {
  assert.equal(OPTION_HISTORY_PAGE_LIMIT, 100);
  assert.equal(OPTION_HISTORY_MAX_ROWS, 500);
  assert.equal(OPTION_HISTORY_MAX_PAGES, 5);
  assert.equal(OPTION_HISTORY_RECENT_LIMIT, 50);
  assert.equal(nextOptionHistoryLimit(0), 100);
  assert.equal(nextOptionHistoryLimit(450), 50);
  assert.equal(nextOptionHistoryLimit(500), 1);

  let existing: OptionOrderView[] = [];
  let pages = 0;
  let before: string | null = null;
  for (let pageIndex = 1; pageIndex <= 5; pageIndex += 1) {
    const start = 1000 - (pageIndex - 1) * 100;
    const ids: Array<[string, number, number]> = Array.from(
      { length: 100 },
      (_, offset) => [String(start - offset), 1, start - offset],
    );
    const nextBefore = String(start - 100);
    const merged = mergeOptionHistoryPage({
      existing,
      page: page(ids, nextBefore, true),
      pages: (pages += 1),
      before,
    });
    existing = merged.rows;
    before = merged.nextBefore;
    assert.equal(merged.hasMore, pageIndex < 5);
    assert.equal(merged.truncated, pageIndex === 5);
  }
  assert.equal(existing.length, 500);
  assert.equal(before, null);

  // A complete page set that ends before the cap is not truncated.
  const complete = mergeOptionHistoryPage({
    existing: [],
    page: page([["101", 1, 300], ["102", oldContract, 200]], null, false),
    pages: 1,
    before: null,
  });
  assert.equal(complete.loaded, 2);
  assert.equal(complete.hasMore, false);
  assert.equal(complete.truncated, false);
  assert.equal(complete.nextBefore, null);

  // Cursor bugs are surfaced rather than silently retrying the same page.
  assert.throws(
    () =>
      mergeOptionHistoryPage({
        existing: [],
        page: page([["1", 1, 10]], null, true),
        pages: 1,
        before: null,
      }),
    /cursor missing/,
  );
  assert.throws(
    () =>
      mergeOptionHistoryPage({
        existing: [],
        page: page([["1", 1, 10]], "9", true),
        pages: 1,
        before: "9",
      }),
    /cursor did not advance/,
  );
});


test("history preview clamps the recent snapshot and avoids leaking older snapshot rows", () => {
  const recent = Array.from(
    { length: 80 },
    (_, index) => orderView(`r${80 - index}`, 1, 80 - index),
  );
  const window = boundOptionHistoryRecent(recent);
  assert.equal(window.length, 50);
  assert.equal(window[0].order.id, "r80");
  assert.equal(window[49].order.id, "r31");

  const history = Array.from(
    { length: 100 },
    (_, index) => orderView(`h${200 - index}`, 1, 200 - index),
  );
  // Snapshot rows newer than the loaded page are live updates; rows older
  // than the page boundary stay hidden until Load more.
  const snapshot = [
    orderView("live", 1, 201, "Open"),
    ...history.slice(0, 50),
    ...Array.from(
      { length: 50 },
      (_, index) => orderView(`older${100 - index}`, 1, 100 - index),
    ),
  ];
  const merged = mergeBoundedOptionHistory({ recent: snapshot, history });
  assert.equal(merged.length, 101);
  assert.equal(merged[0].order.id, "live");
  assert.equal(merged.some((row) => row.order.id.startsWith("older")), false);
  assert.equal(merged.at(-1)?.order.id, "h101");

  // Even a pathological recent burst cannot push the history past its cap.
  const burst = Array.from(
    { length: 600 },
    (_, index) => orderView(`burst${600 - index}`, 1, 600 - index),
  );
  const capped = mergeBoundedOptionHistory({ recent: burst, history });
  assert.equal(capped.length, OPTION_HISTORY_MAX_ROWS);
  assert.equal(mergeBoundedOptionHistory({ recent: burst, history: [] }).length, 0);
});

test("history merge overlays live recent rows over loaded history and sorts newest first", () => {
  const history = [
    orderView("old", oldContract, 50),
    orderView("live", 1, 200, "Open"),
  ];
  const recent = [orderView("live", 1, 200, "Filled")];
  const merged = mergeOptionOrderHistory(recent, history);
  assert.deepEqual(
    merged.map((row) => row.order.id),
    ["live", "old"],
  );
  assert.equal(merged[0].order.state, "Filled");
  assert.equal(merged[1].order.contract, oldContract);
  // The recent-only fallback preserves the snapshot order (no history sort).
  const recentOnly = mergeOptionOrderHistory(
    [orderView("b", 1, 1), orderView("a", 1, 2)],
    null,
  );
  assert.deepEqual(
    recentOnly.map((row) => row.order.id),
    ["b", "a"],
  );
});

test("history tab and status copy show loaded/bounded and recent-window labels", () => {
  const idle = initialOptionHistoryViewState(50);
  assert.equal(optionHistoryTabCount(idle), "50 recent");
  assert.match(optionHistoryStatusText(idle), /Recent 50/);
  const loading = { ...idle, status: "loading" as const, loaded: 100 };
  assert.equal(optionHistoryTabCount(loading), "100 loaded");
  assert.match(optionHistoryStatusText(loading), /Loading.*100.*recent snapshot 50/);
  const loaded = {
    ...idle,
    status: "loaded" as const,
    loaded: 100,
    hasMore: true,
    nextBefore: "42",
  };
  assert.equal(optionHistoryTabCount(loaded), "100+");
  assert.match(optionHistoryStatusText(loaded), /Loaded 100 orders · more available/);
  const loadingMore = { ...loaded, loadingMore: true };
  assert.match(optionHistoryStatusText(loadingMore), /Loading more order history/);
  const complete = { ...loaded, hasMore: false, nextBefore: null };
  assert.equal(optionHistoryTabCount(complete), "100");
  assert.match(
    optionHistoryStatusText(complete),
    /^Loaded 100 orders · recent snapshot 50$/,
  );
  const truncated = {
    ...loaded,
    loaded: 500,
    hasMore: false,
    nextBefore: null,
    truncated: true,
  };
  assert.equal(optionHistoryTabCount(truncated), "500+");
  assert.match(optionHistoryStatusText(truncated), /UI limit 500/);
  const error = {
    ...idle,
    status: "error" as const,
    error: "options ledger unavailable",
  };
  assert.match(
    optionHistoryStatusText(error),
    /Could not load order history: options ledger unavailable/,
  );
  assert.match(
    optionHistoryStatusText({ ...loaded, error: "network down" }),
    /Could not load more order history: network down.*more available/,
  );
});

test("retained contract metadata resolves historical labels and terms", () => {
  const metadata = [
    {
      contractId: oldContract,
      symbol: "QQQ-261216-680-P",
      expiryTs: 1_797_454_800_000,
      settlementTs: 1_797_454_860_000,
      strike: "680",
      right: "put",
      status: "expiry_halt",
      multiplier: "100",
      priceTick: "0.01",
      qtyStep: "1",
    },
    {
      contractId: 42,
      expiryTs: 1_798_156_800_000,
      strike: "630.00",
      right: "Call",
      status: "Trading",
    },
  ];
  const map = historicalOptionContracts(metadata, "QQQ");
  assert.equal(map.get(oldContract)?.symbol, "QQQ-261216-680-P");
  assert.equal(map.get(oldContract)?.status, "expiry_halt");
  assert.equal(map.get(oldContract)?.settlementTs, 1_797_454_860_000);
  // Without an explicit symbol the public contract symbol is rebuilt.
  assert.equal(map.get(42)?.symbol, "QQQ-261225-630-C");
  assert.equal(map.get(42)?.status, "trading");
  const parsed = historicalOptionContractRecord(metadata[0], "QQQ");
  assert.equal(parsed?.contract, oldContract);
  assert.equal(parsed?.right, "put");
  assert.equal(parsed?.strike, "680");
});

test("BFF history fetch uses underlying scope and reads cursor headers", async () => {
  const urls: string[] = [];
  const original = globalThis.fetch;
  globalThis.fetch = (async (input) => {
    const url = String(input);
    urls.push(url);
    if (url.startsWith("/options/v1/orders")) {
      return new Response(JSON.stringify([orderView("7", oldContract, 55)]), {
        status: 200,
        headers: {
          "content-type": "application/json",
          "X-Options-Next-Before": "42",
          "X-Options-Has-More": "true",
        },
      });
    }
    return new Response(JSON.stringify([{ contractId: oldContract }]), {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  }) as typeof fetch;
  try {
    const first = await fetchOptionOrderHistoryPage({
      underlying: "QQQ",
      userId: 7,
    });
    assert.match(urls[0], /\/options\/v1\/orders\?/);
    assert.match(urls[0], /underlying=QQQ/);
    assert.doesNotMatch(urls[0], /symbol=/);
    assert.match(urls[0], /limit=100/);
    assert.equal(first.orders.length, 1);
    assert.equal(first.hasMore, true);
    assert.equal(first.nextBefore, "42");

    const contracts = await getOptionContracts("QQQ");
    assert.match(urls[1], /\/options\/v1\/contracts\?underlying=QQQ/);
    assert.equal(contracts[0].contractId, oldContract);
  } finally {
    globalThis.fetch = original;
  }
});
