// Single-flight refresh coalescing tests.

import assert from "node:assert/strict";
import { test } from "node:test";

import { createSingleFlight } from "../src/lib/refresh";

function deferred() {
  let resolve!: () => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test("concurrent refresh requests keep one request in flight and one trailing", async () => {
  const seen: string[] = [];
  const gates: Array<ReturnType<typeof deferred>> = [];
  const runner = createSingleFlight<string>(async (context) => {
    seen.push(context);
    const gate = deferred();
    gates.push(gate);
    await gate.promise;
  });

  assert.equal(runner.isRunning(), false);
  const first = runner.run("first");
  assert.equal(runner.isRunning(), true);
  const second = runner.run("second");
  const third = runner.run("third");
  assert.equal(seen.length, 1);
  assert.equal(seen[0], "first");
  // Both callers share the active loop promise, including the trailing run.
  assert.equal(second, first);
  assert.equal(third, first);

  gates[0].resolve();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(seen, ["first", "third"]);
  assert.equal(gates.length, 2);
  assert.equal(runner.isRunning(), true);
  gates[1].resolve();
  await first;
  assert.equal(runner.isRunning(), false);
});

test("sequential runs execute one at a time after the previous settles", async () => {
  const seen: number[] = [];
  const runner = createSingleFlight<number>(async (context) => {
    seen.push(context);
  });
  await runner.run(1);
  assert.equal(runner.isRunning(), false);
  await runner.run(2);
  await runner.run(3);
  assert.deepEqual(seen, [1, 2, 3]);
});

test("a failing request clears the runner and discards queued work", async () => {
  const seen: string[] = [];
  let fail = true;
  const runner = createSingleFlight<string>(async (context) => {
    seen.push(context);
    if (fail) throw new Error("boom");
  });
  const first = runner.run("first");
  const queued = runner.run("second");
  await assert.rejects(first, /boom/);
  await assert.rejects(queued, /boom/);
  assert.deepEqual(seen, ["first"]);
  assert.equal(runner.isRunning(), false);

  fail = false;
  await runner.run("third");
  assert.deepEqual(seen, ["first", "third"]);
});
