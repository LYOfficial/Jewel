// SPDX-License-Identifier: GPL-3.0-or-later
// Run from web/: node --experimental-strip-types --test scripts/test-review-rounds.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { reviewRounds } from "../src/components/reviewRounds.ts";

const id = (n) => `0195e28d-6794-7000-8053-${String(n).padStart(12, "0")}`;
const run = id(1), pr = id(2), model = id(3);
const source = "a".repeat(40), target = "b".repeat(40), next = "c".repeat(40), moved = "d".repeat(40);
const timestamp = "2026-01-01 00:00:00";
const finding = { severity: "error", file: "src/审校.ts", line: 9, message: "Missing check", suggestion: "Add a test" };

function report(n, verdict, findings, source_oid = source, target_oid = target, confidence = 0.88) {
  return {
    id: id(n), pull_request_id: pr, reviewer: "jewel[reviewer]", edit_revision: 0, submitted_at: timestamp,
    decision: verdict, source_oid, target_oid, findings, confidence,
    body: JSON.stringify({ verdict, findings, confidence }),
  };
}
function event(sequence, state, info) {
  return { sequence, state, info, message: JSON.stringify(info), created_at: timestamp };
}
function published(sequence, source_oid = source) {
  return event(sequence, "PrCreated", { kind: "agent.published", pull_request_id: pr, source_oid });
}
function completed(sequence, review) {
  return event(sequence, "Reviewing", {
    kind: "review.completed", review_id: review.id, run_id: run, pull_request_id: pr, model_id: model,
    source_oid: review.source_oid, target_oid: review.target_oid, verdict: review.decision,
  });
}
const changes = report(4, "request_changes", [finding]);
const approved = report(5, "approve", [{ ...finding, severity: "info" }], next, target, 1);
const escalation = report(6, "escalate", [], next, moved, 0);
const human = {
  ...changes, id: id(7), reviewer: "alice", decision: "comment", confidence: undefined,
  anchor: { path: finding.file, line: finding.line, side: "source" },
};
const start = published(2), done = completed(5, changes);
function replay(events = [start, done], reviews = [changes], head = source, base = target) {
  return reviewRounds(events, run, pr, head, base, reviews);
}

test("replay follows completion sequence across rework and a base-only re-review", () => {
  const events = [
    start, event(3, "Reviewing", { kind: "awaiting review" }),
    event(4, "Reviewing", { kind: "review.started", source_oid: source, pull_request_id: pr, model_id: model }), done,
    event(6, "Rework", { kind: "review.action", decision: changes.decision, review_id: changes.id }),
    published(10, next), completed(13, approved), completed(15, escalation),
  ];
  assert.deepEqual(replay(events, [escalation, human, changes, approved], next, moved), [
    { review: changes, sequence: 5, current: false },
    { review: approved, sequence: 13, current: false },
    { review: escalation, sequence: 15, current: true },
  ]);
});

test("empty, pending and moved diffs do not manufacture a current verdict", () => {
  assert.deepEqual(replay([], [human]), []);
  assert.deepEqual(replay([start], [human]), []);
  const old = [{ review: changes, sequence: 5, current: false }];
  assert.deepEqual(replay([start, done, published(8, next)], [changes], next), old);
  assert.deepEqual(replay([start, done], [changes], source, moved), old);
  assert.deepEqual(replay([start, done], [changes], next), old);
  assert.deepEqual(replay(), [{ review: changes, sequence: 5, current: true }]);
});

test("64-digit OIDs, 32 findings and UTF-8 byte limits are inclusive", () => {
  const f = { ...finding, file: "a".repeat(1024), message: "字".repeat(666) + "ab", line: 0xffffffff, suggestion: "" };
  const review = report(9, "request_changes", [f, ...Array(31).fill(finding)], "1".repeat(64), "2".repeat(64));
  const events = [published(0, review.source_oid), completed(1, review)];
  assert.deepEqual(replay(events, [review], review.source_oid, review.target_oid), [{ review, sequence: 1, current: true }]);
});

test("only the nearest valid publication can establish the reviewed source", () => {
  for (const events of [
    [done], [done, published(6)], [start, published(4, next), done], [start, published(4), done],
    [{ ...start, state: "Working" }, done], [start, { ...done, state: "Working" }],
    [event(2, "PrCreated", { ...start.info, pull_request_id: id(99) }), done],
    [event(2, "PrCreated", { ...start.info, run_id: id(99) }), done],
    [start, done, published(6, "bad")], [start, completed(2, changes)], [start, completed(1, changes)],
    [start, completed(3.5, changes)], [published(-1), done], [start, completed(2 ** 53, changes)],
  ]) assert.equal(replay(events), undefined);
});

test("reject mismatched or malformed identifiers, OIDs, run, model, PR and verdict", () => {
  for (const patch of [
    { review_id: id(99) }, { run_id: id(99) }, { run_id: undefined }, { pull_request_id: id(99) },
    { model_id: "" }, { model_id: undefined }, { source_oid: next }, { target_oid: moved }, { verdict: "approve" },
  ]) assert.equal(replay([start, event(5, "Reviewing", { ...done.info, ...patch })]), undefined);
  for (const patch of [
    { id: "bad" }, { decision: "comment" }, { target_oid: null }, { target_oid: source },
    { target_oid: [target] }, { target_oid: "b".repeat(64) }, { target_oid: target.toUpperCase() },
  ]) {
    const review = { ...changes, ...patch };
    assert.equal(replay([start, completed(5, review)], [review]), undefined);
  }
  for (const args of [["", pr, source, target], [run, "pr", source, target], [run, pr, "bad", target],
    [run, pr, source, "b".repeat(64)], [run, pr, source, 0]]) {
    assert.equal(reviewRounds([], ...args, []), undefined);
  }
});

test("each independent record must match exactly one completion; human JSON is never evidence", () => {
  const copy = { ...changes, id: id(10) };
  for (const reviews of [[], [changes, changes], [changes, copy], [changes, { ...human, id: changes.id }]])
    assert.equal(replay([start, done], reviews), undefined);
  assert.equal(replay([start, done, completed(6, changes)]), undefined);
  assert.equal(replay([start, done, completed(6, copy)], [changes, copy]), undefined);
  assert.equal(replay([start], [changes]), undefined);
  for (const patch of [
    { reviewer: "alice" }, { pull_request_id: id(99) }, { run_id: id(99) }, { decision: "escalate" }, { source_oid: next },
    { target_oid: moved }, { anchor: human.anchor }, { findings: undefined }, { confidence: undefined },
    { body: null }, { body: "a".repeat(65537) }, { submitted_at: "" }, { edit_revision: -1 },
  ]) assert.equal(replay([start, done], [{ ...changes, ...patch }]), undefined);
});

test("malformed confidence, findings and inconsistent decisions fail the entire replay", () => {
  for (const confidence of [null, "0.9", -0.1, 1.01, NaN, Infinity])
    assert.equal(replay([start, done], [{ ...changes, confidence }]), undefined);
  for (const findings of [null, {}, [], [null], Array(33).fill(finding)])
    assert.equal(replay([start, done], [{ ...changes, findings }]), undefined);
  for (const patch of [
    { severity: "low" }, { line: 0 }, { line: 0.5 }, { line: 2 ** 32 }, { message: " \t " },
    { message: "字".repeat(667) }, { suggestion: null }, { suggestion: "字".repeat(667) }, { unexpected: true },
    ...["", "/a", "a//b", "a/.", "../b", "a\\b", "a:b", "a\nb", "a\0b", "字".repeat(342)].map((file) => ({ file })),
  ]) assert.equal(replay([start, done], [{ ...changes, findings: [{ ...finding, ...patch }] }]), undefined);
  assert.equal(replay([start, done, published(8, next), completed(9, approved)],
    [changes, { ...approved, findings: [finding] }], next), undefined);
});

test("invalid collections and rows fail closed without throwing", () => {
  for (const events of [null, {}, [null], [{ sequence: 0 }]]) assert.equal(replay(events, []), undefined);
  for (const reviews of [null, {}, [null], [{}]]) assert.equal(replay([], reviews), undefined);
});
