// Pure background-failure classification tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import { isTransientFeedError } from "../src/lib/feedErrors";

class HttpError extends Error {
  status: number;

  constructor(message: string, status: number) {
    super(message);
    this.status = status;
  }
}

test("transport failures stay silent", () => {
  assert.equal(isTransientFeedError(new TypeError("Failed to fetch")), true);
  assert.equal(isTransientFeedError(new Error("signal is aborted without reason")), true);
  assert.equal(isTransientFeedError(new DOMException("aborted", "AbortError")), true);
});

test("a rolling proxy counts as transient", () => {
  assert.equal(isTransientFeedError(new HttpError("502 Bad Gateway", 502)), true);
  assert.equal(isTransientFeedError(new HttpError("503 Service Unavailable", 503)), true);
  assert.equal(isTransientFeedError(new HttpError("504 Gateway Timeout", 504)), true);
});

test("actionable API rejections still surface", () => {
  assert.equal(isTransientFeedError(new HttpError("insufficient collateral", 400)), false);
  assert.equal(isTransientFeedError(new HttpError("unknown contract", 404)), false);
  assert.equal(isTransientFeedError(new HttpError("internal error", 500)), false);
});
