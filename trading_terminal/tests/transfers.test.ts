// Transfer validation/history helper tests. Run with `npm test`.

import assert from "node:assert/strict";
import { test } from "node:test";

import {
  filterTransferHistory,
  floorMaxAmount,
  friendlyTransferError,
  legStateLabel,
  mergeSpotBalances,
  validateTransferAmount,
} from "../src/lib/transfers";
import { DeskError } from "../src/lib/desk";
import type { DeskWalletTransfer } from "../src/lib/types";

test("Max floors 18-scale dust to the asset precision", () => {
  assert.equal(floorMaxAmount("16463.914509000000000029", 2), "16463.91");
  assert.equal(floorMaxAmount("999168.5808261", 2), "999168.58");
  assert.equal(floorMaxAmount("0.0000001", 2), "0");
});

test("transfer amount validates positive, precision and real source balance", () => {
  assert.equal(validateTransferAmount("", "10", "USDT", 2).valid, false);
  assert.equal(validateTransferAmount("abc", "10", "USDT", 2).valid, false);
  assert.equal(validateTransferAmount("-5", "10", "USDT", 2).valid, false);
  assert.equal(validateTransferAmount("0", "10", "USDT", 2).valid, false);
  assert.equal(validateTransferAmount("1.234", "10", "USDT", 2).valid, false);
  assert.equal(validateTransferAmount("10.01", "10", "USDT", 2).valid, false);
  const ok = validateTransferAmount("1.25", "10", "USDT", 2);
  assert.equal(ok.valid, true);
  assert.equal(ok.normalized, "1.25");
  assert.match(validateTransferAmount("99", "10", "USDT", 2).error ?? "", /exceeds/);
});

test("technical leg states map to Pending/Completed/Failed", () => {
  assert.equal(legStateLabel("spot_source_applied"), "Pending");
  assert.equal(legStateLabel("spot_destination_applied"), "Completed");
  assert.equal(legStateLabel("perp_applied"), "Completed");
  assert.equal(legStateLabel("complete"), "Completed");
  assert.equal(legStateLabel("failed"), "Failed");
  assert.equal(legStateLabel("pending"), "Pending");
});

test("plain-text 400 deserialize errors become a friendly transfer message", () => {
  const error = new DeskError("400 Bad Request", 400, null);
  assert.match(friendlyTransferError(error), /valid amount/);
});

test("history filters by route, direction and paginates", () => {
  const base = {
    user: 1,
    asset: 1,
    amount: "1",
    reason: "",
    updated_ms: 1,
    updated_seq: 1,
  };
  const rows: DeskWalletTransfer[] = [
    { ...base, transfer_id: "1", direction: "deposit", state: "complete", created_ms: 10, account: "perp" },
    { ...base, transfer_id: "2", direction: "withdraw", state: "complete", created_ms: 20, account: "perp" },
    { ...base, transfer_id: "3", direction: "deposit", state: "failed", created_ms: 30, account: "options" },
  ];
  const perp = filterTransferHistory(rows, { route: "perp", pageSize: 1, page: 1 });
  assert.equal(perp.total, 2);
  assert.equal(perp.pages, 2);
  assert.equal(perp.rows[0].transfer_id, "2");
  const p2 = filterTransferHistory(rows, { route: "perp", pageSize: 1, page: 2 });
  assert.equal(p2.rows[0].transfer_id, "1");
  const deposits = filterTransferHistory(rows, { direction: "deposit", pageSize: 10 });
  assert.deepEqual(deposits.rows.map((row) => row.transfer_id), ["3", "1"]);
});


test("wallet merges all spot-ledger assets including bridge USDT", () => {
  const merged = mergeSpotBalances(
    {
      gbpusd: {
        balances: [
          { asset: "GBP", free: "100", locked: "0" },
          { asset: "USD", free: "200", locked: "0" },
          { asset: "USDT", free: "300", locked: "0" },
        ],
      },
      eurusd: {
        balances: [
          { asset: "USD", free: "999", locked: "0" },
          { asset: "USDT", free: "300", locked: "0" },
        ],
      },
    },
    ["gbpusd", "eurusd"],
  );
  assert.deepEqual(merged.map((row) => row.asset), ["GBP", "USD", "USDT"]);
  assert.equal(merged.find((row) => row.asset === "USDT")?.free, "300");
  assert.equal(merged.find((row) => row.asset === "USD")?.free, "200");
});


test("wallet Spot->Perp USDT and Spot->Options USD transfers validate source and floor Max", () => {
  const spotUsdt = "16463.914509000000000029";
  const usdtMax = floorMaxAmount(spotUsdt, 2);
  assert.equal(usdtMax, "16463.91");
  assert.equal(validateTransferAmount("16463.92", usdtMax, "USDT", 2).valid, false);
  assert.equal(validateTransferAmount("16463.91", usdtMax, "USDT", 2).valid, true);
  const spotUsd = "958299.999000000000000001";
  assert.equal(floorMaxAmount(spotUsd, 2), "958299.99");
  assert.equal(validateTransferAmount("958299.99", "958299.99", "USD", 2).valid, true);
  assert.equal(validateTransferAmount("99999999", "958299.99", "USD", 2).valid, false);
});
