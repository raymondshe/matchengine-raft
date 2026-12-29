import assert from "node:assert/strict";
import { test } from "node:test";

import { parseUserIdInput, sanitizeUserIdInput } from "../src/lib/userIdInput";

test("user id input sanitizer keeps digits and lets the field stay empty", () => {
  assert.equal(sanitizeUserIdInput(""), "");
  assert.equal(sanitizeUserIdInput("1000"), "1000");
  assert.equal(sanitizeUserIdInput(" 1,000 "), "1000");
  assert.equal(sanitizeUserIdInput("user-42"), "42");
  assert.equal(sanitizeUserIdInput("abc"), "");
});

test("user id parser normalizes drafts and falls back on empty or invalid text", () => {
  assert.equal(parseUserIdInput("1000", 1), 1000);
  assert.equal(parseUserIdInput("001000", 1), 1000);
  assert.equal(parseUserIdInput("0", 7), 0);
  assert.equal(parseUserIdInput("", 7), 7);
  assert.equal(parseUserIdInput("   ", 7), 7);
  assert.equal(parseUserIdInput("abc", 7), 7);
  assert.equal(parseUserIdInput("9".repeat(400), 7), 7);
});
