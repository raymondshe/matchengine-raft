// Options history pagination/metadata tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  collectOptionOrderHistory,
  mergeOptionOrderHistory,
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

test("underlying-wide history follows every cursor page and keeps old contracts", async () => {
  const cursors: Array<string | null> = [];
  const pages: OptionOrderHistoryPageLike[] = [
    page([["101", 1, 300], ["102", 1, 200]], "200", true),
    page([["103", oldContract, 100], ["101", 1, 300]], "100", true),
    // Exact-multiple trailing empty page from the BFF.
    page([], null, false),
  ];
  const snapshots: number[] = [];
  const result = await collectOptionOrderHistory(
    async (before) => {
      cursors.push(before);
      const next = pages.shift();
      assert.ok(next, "unexpected extra page request");
      return next;
    },
    { onPage: (rows) => snapshots.push(rows.length) },
  );
  assert.deepEqual(cursors, [null, "200", "100"]);
  assert.equal(result.pages, 3);
  assert.equal(result.truncated, false);
  assert.equal(result.rows.length, 3);
  assert.deepEqual(
    result.rows.map((row) => row.order.id),
    ["101", "102", "103"],
  );
  assert.ok(result.rows.some((row) => row.order.contract === oldContract));
  assert.deepEqual(snapshots, [2, 3, 3]);
});

test("history pagination reports truncation at the page cap and rejects stalled cursors", async () => {
  const limited = await collectOptionOrderHistory(
    async (before) =>
      page(
        [["1", 1, 10]],
        String(Number(before ?? "8") + 1),
        true,
      ),
    { maxPages: 2 },
  );
  assert.equal(limited.pages, 2);
  assert.equal(limited.truncated, true);
  assert.equal(limited.rows.length, 1);

  await assert.rejects(
    () =>
      collectOptionOrderHistory(async () =>
        page([["1", 1, 10]], "9", true),
      ),
    /cursor did not advance/,
  );
  await assert.rejects(
    () =>
      collectOptionOrderHistory(async () =>
        page([["1", 1, 10]], null, true),
      ),
    /cursor missing/,
  );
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

test("history tab and status copy show loaded/total and recent-window labels", () => {
  const base = {
    loaded: 0,
    recent: 50,
    total: null,
    truncated: false,
    error: null,
  };
  const idle = { ...base, status: "idle" as const };
  assert.equal(optionHistoryTabCount(idle), "50 recent");
  assert.match(optionHistoryStatusText(idle), /Recent 50/);
  const loading = { ...base, status: "loading" as const, loaded: 512 };
  assert.equal(optionHistoryTabCount(loading), "512 loaded");
  assert.match(optionHistoryStatusText(loading), /Loading.*512.*recent snapshot 50/);
  const loaded = {
    ...base,
    status: "loaded" as const,
    loaded: 200,
    total: 200,
  };
  assert.equal(optionHistoryTabCount(loaded), "200");
  assert.match(
    optionHistoryStatusText(loaded),
    /Loaded 200 of 200 orders · recent snapshot 50/,
  );
  const truncated = {
    ...loaded,
    loaded: 65_536,
    total: 65_536,
    truncated: true,
  };
  assert.match(optionHistoryStatusText(truncated), /pagination limit reached/);
  const error = {
    ...base,
    status: "error" as const,
    loaded: 512,
    error: "options ledger unavailable",
  };
  assert.match(
    optionHistoryStatusText(error),
    /Could not load full history: options ledger unavailable/,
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
    assert.match(urls[0], /limit=512/);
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
