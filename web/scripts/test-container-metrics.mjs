// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { sampleSeries, sampleInterval, sampleLimit, trendPoints, validStats } from "../src/components/containerMetrics.ts";

const initial = { cpu: 212.25, memory: 100, limit: 1024, rx: 20, tx: 12, read: 1, write: 100 };
const sample = (at, changes) => ({ sampled_at: at, stats: { ...initial, ...changes } });

test("actual elapsed UTC time, fractional rates and independent counter resets", () => {
  const rows = [
    sample("2026-01-01 00:00:09", { rx: 2, tx: 29, read: 100, write: 9 }),
    sample("2026-01-01 00:00:01", { cpu: null, memory: null, rx: 40, tx: 28, read: 2 }),
    sample("2025-12-31 23:59:59"),
  ];
  const [newest, mid, first] = trendPoints(rows);
  assert.deepEqual([first.x, mid.x, newest.x], [0, 0.2, 1]);
  assert.deepEqual([mid.rx, mid.tx, mid.read, mid.write, mid.seconds], [10, 8, 0.5, 0, 2]);
  assert.deepEqual([newest.rx, newest.tx, newest.read, newest.write, newest.seconds], [null, 0.125, 12.25, null, 8]);
  assert.deepEqual([mid.cpu, mid.memory, newest.cpu], [null, null, 212.25]);
  assert.deepEqual([first.rx, first.tx, first.read, first.write, first.seconds], [null, null, null, null, null]);
  assert.equal(rows[0].stats.tx, 29);
});

test("same-second readings stay distinct with no fabricated rates", () => {
  const stamp = "2024-02-29 12:00:00";
  const items = [sample(stamp, { rx: 50 }), sample(stamp, { cpu: 0 })];
  const [first, second] = trendPoints(items);
  assert.deepEqual([first.x, first.rx, first.write, first.seconds, second.x, second.cpu], [0.5, null, null, null, 0.5, 0]);
  assert.deepEqual(trendPoints([]), []);
  assert.equal(trendPoints(items.slice(0, 1))[0].rx, null);
});

test("reject missing fields, invalid CPU, extra data and unsafe byte counts", () => {
  assert.equal(validStats(initial), true);
  assert.equal(validStats({ ...initial, memory: null, limit: null, cpu: null, tx: Number.MAX_SAFE_INTEGER }), true);
  for (const change of [{ rx: 2 ** 53 }, { tx: 0.3 }, { read: -1 }, { write: null }, { memory: 1.2 },
    { cpu: Infinity }, { cpu: NaN }, { limit: undefined }, { detail: "unexpected" }])
    assert.equal(validStats({ ...initial, ...change }), false);
  assert.equal(validStats(null), false);
});

test("bounded serial sampling spaces completed requests and has no final timer", async () => {
  const order = [];
  await sampleSeries(new AbortController().signal, async (n) => {
    order.push(n);
    await Promise.resolve();
    order.push(-n);
  }, async () => { order.push("wait"); });
  assert.equal(sampleLimit, 12);
  assert.equal(sampleInterval, 10);
  assert.deepEqual(order, Array.from({ length: 12 }, (_, i) => [i + 1, -i - 1, "wait"]).flat().slice(0, -1));
});

test("no retry on rejection or cancellation before, during or between reads", async () => {
  for (const when of ["before", "during", "waiting", "failure"]) {
    const controller = new AbortController();
    let calls = 0;
    if (when === "before") controller.abort();
    await assert.rejects(sampleSeries(controller.signal, async () => {
      calls++;
      if (when === "failure") throw new Error("denied");
      if (when === "during") controller.abort();
    }, async () => { if (when === "waiting") controller.abort(); }));
    assert.equal(calls, when === "before" ? 0 : 1);
  }
});
