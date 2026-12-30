// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { costTotal, usd, validMonth, validReport } from "../src/components/usageReport.ts";

function range(from = "2024-02-01", n = 29, as_of = "2024-03-15") {
  const days = Array.from({ length: n }, (_, i) => ({
    label: new Date(Date.parse(from) + 86400000 * i).toISOString().slice(0, 10),
    requests: 0, input_tokens: 0, output_tokens: 0,
    cost: {
      settled_requests: 0, reserved_requests: 0, unpriced_requests: 0,
      settled_microcents: "0", reserved_microcents: "0",
    },
  }));
  return { days, as_of, models: [], repositories: [] };
}

test("UTC history distinguishes rolling, complete, leap and current calendar months", () => {
  assert.ok(validReport(range("2024-02-15", 30), ""));
  assert.ok(validReport(range(), "2024-02"));
  assert.ok(validReport(range("2024-03-01", 15), "2024-03"));
  assert.ok(validReport(range("2024-01-01", 31), "2024-01"));
  assert.ok(validReport(range("2023-02-01", 28), "2023-02"));
  assert.ok(validReport(range("2024-02-01", 1, "2024-02-01"), "2024-02"));
  for (const wrong of ["", "2024-2", "2024-00", "2024-13", "2024-02 ", "1969-12"]) assert.ok(!validMonth(wrong));
  for (const wrong of ["", "2024-03", "2024-01", "2024-04"]) assert.ok(!validReport(range(), wrong));
  assert.ok(!validReport(range("2024-03-01", 16), "2024-03"));
  assert.ok(!validReport(range("2024-02-01", 29, "2024-02-31"), "2024-02"));
  const { days } = range();
  for (const broken of [null, [], days.slice(1), [days[1], ...days.slice(1)], [null, ...days.slice(1)]])
    assert.ok(!validReport({ ...range(), days: broken }, "2024-02"));
});

test("exact amounts survive aggregation above the JS integer limit without rounding tiny calls", () => {
  const data = range();
  for (const d of data.days.slice(0, 2)) {
    Object.assign(d, { requests: 3, input_tokens: 1000000000 });
    Object.assign(d.cost, {
      settled_requests: 1, reserved_requests: 1, unpriced_requests: 1,
      settled_microcents: "9007199254740993", reserved_microcents: "1",
    });
  }
  data.models = [{ ...data.days[0], label: "model" }];
  data.repositories = [{ ...data.days[0], label: "alice/repo" }];
  assert.ok(validReport(data, "2024-02"));
  const total = costTotal(data.days);
  assert.deepEqual(total, {
    settled_requests: 2, reserved_requests: 2, unpriced_requests: 2,
    settled_microcents: "18014398509481986", reserved_microcents: "2",
  });
  assert.equal(usd(total.settled_microcents), "USD 180143985.09481986");
  assert.equal(usd(total.reserved_microcents), "USD 0.00000002");
  assert.equal(usd("0"), "USD 0.00");
  assert.equal(usd("10000000"), "USD 0.10");
  assert.equal(usd("1300000000"), "USD 13.00");
});

test("reject malformed cost records, impossible totals and rankings from a different window", () => {
  const valid = range();
  Object.assign(valid.days[0], { requests: 1, input_tokens: 5 });
  valid.days[0].cost.unpriced_requests = 1;
  assert.ok(validReport(valid, "2024-02"));
  for (const invalid of [null, 0, 1.5, "1e3", "0xff", "+1", "-1", "01", "", "9".repeat(31), "50000001"]) {
    const data = structuredClone(valid);
    Object.assign(data.days[0].cost, { unpriced_requests: 0, settled_requests: 1, settled_microcents: invalid });
    assert.ok(!validReport(data, "2024-02"));
  }
  for (const patch of [{ reserved_microcents: "1" }, { settled_requests: 1 }, { unpriced_requests: -1 }]) {
    const data = structuredClone(valid);
    Object.assign(data.days[0].cost, patch);
    assert.ok(!validReport(data, "2024-02"));
  }
  const row = valid.days[0];
  assert.ok(!validReport({ ...valid, repositories: [row, row] }, "2024-02"));
  assert.ok(!validReport({ ...valid, models: [{ ...row, output_tokens: 1 }] }, "2024-02"));
  assert.ok(!validReport({ ...valid, models: [null] }, "2024-02"));
  assert.ok(!validReport({ ...valid, days: [{ ...row, cost: null }, ...valid.days.slice(1)] }, "2024-02"));
});
