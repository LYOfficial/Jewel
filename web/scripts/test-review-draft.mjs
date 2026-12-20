// SPDX-License-Identifier: GPL-3.0-or-later
// Run from web/: node --experimental-strip-types --test scripts/test-review-draft.mjs
import assert from "node:assert/strict";
import { createCipheriv, hkdfSync, randomBytes } from "node:crypto";
import test from "node:test";
import { openReviewDraft, openSummaryDraft } from "../src/components/reviewDraft.ts";

const pr = "ed863c23-4b83-4dda-84dc-1068802550ce";
const token = randomBytes(32).toString("base64url");
const draft = {
  source: "a".repeat(40), target: "b".repeat(40), revision: 0,
  anchor: { path: "src/审校.ts", side: "target", line: 1 },
  body: "  Please review this change.\n", severity: "warning", suggestion: "请检查边界。",
};
const summary = {
  source: draft.source, target: draft.target, revision: 3,
  body: "  核对检查结果 😀\r\nPlease explain /hold.\n",
};

function replace(t, name, value) {
  const old = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { configurable: true, value });
  t.after(() => {
    if (old) Object.defineProperty(globalThis, name, old);
    else delete globalThis[name];
  });
}

function tab(t) {
  const items = new Map();
  replace(t, "sessionStorage", {
    getItem: (k) => items.get(k) ?? null,
    setItem: (k, v) => items.set(k, v),
    removeItem: (k) => items.delete(k),
  });
  return items;
}

// Construct a v1 record independently of the browser implementation.
function v1Record(domain, value) {
  const derive = (purpose) => Buffer.from(hkdfSync("sha256", token, domain, `${purpose}:${pr}`, 32));
  const slot = `${domain}:${derive("slot").toString("base64")}`;
  const iv = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", derive("key"), iv);
  cipher.setAAD(Buffer.from(slot));
  const encrypted = cipher.update(JSON.stringify({ saved: Date.now(), draft: value }));
  return [slot, Buffer.concat([iv, encrypted, cipher.final(), cipher.getAuthTag()]).toString("base64")];
}

test("existing inline v1 records reopen and update in the original slot", async (t) => {
  const items = tab(t);
  const [slot, raw] = v1Record("jewel:review-draft:v1", { ...draft, body: "/hold" });
  items.set(slot, raw);
  const store = await openReviewDraft(pr, token);
  assert.deepEqual(await store.read(), { ...draft, body: "/hold", pending: false });
  await store.save({ ...draft, pending: true });
  assert.deepEqual([...items.keys()], [slot]);
  assert.notEqual(items.get(slot), raw);
  assert.deepEqual(await (await openReviewDraft(pr, token)).read(), { ...draft, pending: true });
});

test("one opaque slot, fresh nonce on each save, exact text and pending state across reopen", async (t) => {
  const items = tab(t);
  const store = await openReviewDraft(pr, token);
  assert.equal(await store.read(), null);
  await store.save(draft);
  const [[slot, first]] = items;
  for (const secret of [pr, token, draft.body, draft.suggestion, draft.source, draft.anchor.path]) {
    assert.ok(!slot.includes(secret) && !first.includes(secret));
  }
  assert.deepEqual(await store.read(), { ...draft, pending: false });
  await store.save(draft);
  assert.notEqual(items.get(slot).slice(0, 16), first.slice(0, 16));
  for (const pending of [true, false]) {
    await store.save({ ...draft, pending });
    assert.deepEqual(await (await openReviewDraft(pr, token)).read(), { ...draft, pending });
  }
  assert.equal(items.size, 1);
  store.clear();
  assert.equal(items.size, 0);
  assert.equal(await store.read(), null);
});

test("different PRs and sessions are isolated, even when ciphertext is copied", async (t) => {
  const items = tab(t);
  const store = await openReviewDraft(pr, token);
  await store.save(draft);
  const [[slot, raw]] = items;
  for (const other of [await openReviewDraft("other", token), await openReviewDraft(pr, randomBytes(32).toString("base64url"))]) {
    assert.equal(await other.read(), null);
    await other.save(draft);
    const next = [...items.keys()].find((k) => k !== slot);
    assert.ok(next);
    items.set(next, raw);
    await assert.rejects(other.read());
    other.clear();
    assert.equal(items.get(slot), raw);
  }
  assert.equal(items.size, 1);
});

test("24 hours is exclusive; future dates and expired drafts require explicit clear", async (t) => {
  const items = tab(t);
  const saved = Date.now();
  const day = 86400000;
  const clock = t.mock.method(Date, "now", () => saved);
  for (const [open, value] of [[openReviewDraft, draft], [openSummaryDraft, summary]]) {
    const store = await open(pr, token);
    clock.mock.mockImplementation(() => saved);
    await store.save(value);
    clock.mock.mockImplementation(() => saved + day - 1);
    assert.ok(await store.read());
    for (const delta of [day, day + 1, -1]) {
      clock.mock.mockImplementation(() => saved + delta);
      await assert.rejects(store.read());
      assert.equal(items.size, 1);
    }
    store.clear();
    assert.equal(await store.read(), null);
  }
});

test("empty, oversized, malformed, truncated or modified records throw and remain clearable", async (t) => {
  const items = tab(t);
  const store = await openReviewDraft(pr, token);
  await store.save(draft);
  const [[slot, raw]] = items;
  const changed = Buffer.from(raw, "base64");
  changed[16] ^= 1;
  for (const bad of ["", "a".repeat(900000), "!".repeat(80), raw + "\n", raw.slice(0, -4), changed.toString("base64")]) {
    items.set(slot, bad);
    await assert.rejects(store.read());
    assert.equal(items.get(slot), bad);
    store.clear();
    assert.equal(await store.read(), null);
  }
});

test("UTF-8 byte limits, escaped JSON, both hash widths and suggestion-only drafts", async (t) => {
  tab(t);
  const store = await openReviewDraft(pr, token);
  for (const fields of [
    { body: "😀".repeat(25000), suggestion: "é".repeat(1000) },
    { body: "\u0001".repeat(100000), suggestion: "\u0001".repeat(2000) },
    { source: "1".repeat(64), target: "2".repeat(64), body: "", severity: "info" },
    { anchor: { path: "a", side: "source", line: 0xffffffff }, severity: "", suggestion: "" },
  ]) {
    const value = { ...draft, ...fields, pending: false };
    await store.save(value);
    assert.deepEqual(await store.read(), value);
  }
});

test("invalid fields, including non-boolean pending, cannot overwrite the current draft", async (t) => {
  const items = tab(t);
  const store = await openReviewDraft(pr, token);
  await store.save({ ...draft, pending: true });
  const before = [...items];
  for (const fields of [
    { source: "abc" }, { source: "z".repeat(40) }, { target: "c".repeat(64) }, { target: null },
    { revision: -1 }, { revision: 1.5 }, { revision: 2 ** 53 }, { severity: "fatal" },
    { body: "\t", suggestion: " " }, { body: 1 }, { body: "x\0" }, { suggestion: "\0" }, { body: "\ud800" },
    { body: "😀".repeat(25000) + "x" }, { suggestion: "é".repeat(1000) + "x" },
    ...[null, 1, "false", undefined, {}].map((pending) => ({ pending })),
    { anchor: null },
    ...["", "../a", "/a", "a/../b", "a\\b", "x\0", "é".repeat(2049)].map((path) => ({ anchor: { ...draft.anchor, path } })),
    ...[0, -1, 1.5, 2 ** 32, "1"].map((line) => ({ anchor: { ...draft.anchor, line } })),
    { anchor: { ...draft.anchor, side: "both" } },
  ]) await assert.rejects(store.save({ ...draft, ...fields }));
  assert.deepEqual([...items], before);
});

test("decrypted input is validated again, with a default only for omitted pending", async (t) => {
  tab(t);
  const store = await openReviewDraft(pr, token);
  await store.save(draft);
  let payload = { saved: Date.now(), draft };
  t.mock.method(crypto.subtle, "decrypt", async () => new TextEncoder().encode(JSON.stringify(payload)).buffer);
  assert.deepEqual(await store.read(), { ...draft, pending: false });
  for (const fields of [{ pending: null }, { pending: "true" }, { revision: -1 }, { anchor: {} }]) {
    payload.draft = { ...draft, ...fields };
    await assert.rejects(store.read());
  }
  payload = { draft };
  await assert.rejects(store.read());
  store.clear();
  assert.equal(await store.read(), null);
});

test("concurrent saves, clears and reads across handles cannot restore stale content", async (t) => {
  tab(t);
  const a = await openReviewDraft(pr, token);
  const b = await openReviewDraft(pr, token);
  const interrupted = a.save(draft);
  b.clear();
  await assert.rejects(interrupted);
  assert.equal(await a.read(), null);
  const next = { ...draft, anchor: { ...draft.anchor }, pending: true };
  const old = a.save(draft);
  const current = b.save(next);
  next.anchor.line = 42;
  next.pending = false;
  await Promise.all([assert.rejects(old), current]);
  assert.throws(() => a.clear());
  await assert.rejects(a.save(draft));
  assert.deepEqual(await a.read(), { ...draft, pending: true });
  const reading = a.read();
  const saving = b.save(draft);
  a.clear();
  await Promise.all([assert.rejects(reading), assert.rejects(saving)]);
  assert.equal(await b.read(), null);
});

test("invalid scope, unavailable Web Crypto and blocked storage fail closed", async (t) => {
  const items = tab(t);
  for (const bad of ["", " ", "x\0", "\ud800", "x".repeat(257)]) await assert.rejects(openReviewDraft(bad, token));
  for (const bad of ["", null, "short", " ".repeat(43)]) await assert.rejects(openReviewDraft(pr, bad));
  const store = await openReviewDraft(pr, token);
  const denied = () => { throw new Error("denied"); };
  sessionStorage.setItem = denied;
  await assert.rejects(store.save(draft), /denied/);
  assert.equal(items.size, 0);
  sessionStorage.removeItem = denied;
  assert.throws(() => store.clear(), /denied/);
  sessionStorage.getItem = denied;
  await assert.rejects(store.read(), /denied/);
  await assert.rejects(openReviewDraft(pr, token), /denied/);
  replace(t, "crypto", undefined);
  await assert.rejects(openReviewDraft(pr, token), /unavailable/);
});

test("no sessionStorage means no draft handle", async (t) => {
  replace(t, "sessionStorage", undefined);
  await assert.rejects(openReviewDraft(pr, token), /unavailable/);
  await assert.rejects(openSummaryDraft(pr, token), /unavailable/);
});

test("summary and inline writes, reads and clears stay isolated for the same session and PR", async (t) => {
  const items = tab(t);
  const inline = await openReviewDraft(pr, token);
  const store = await openSummaryDraft(pr, token);
  assert.equal(await store.read(), null);
  const encrypt = t.mock.method(crypto.subtle, "encrypt");
  await Promise.all([store.save({ ...summary, anchor: draft.anchor, extra: "ignored" }), inline.save(draft)]);
  const payload = JSON.parse(Buffer.from(encrypt.mock.calls[0].arguments[2]).toString());
  assert.deepEqual(payload, { saved: payload.saved, draft: { ...summary, pending: false } });
  assert.equal(items.size, 2);
  const slot = [...items.keys()].find((key) => key.startsWith("jewel:summary-draft:v1:"));
  const inlineSlot = [...items.keys()].find((key) => key.startsWith("jewel:review-draft:v1:"));
  const raw = items.get(slot);
  for (const secret of [pr, token, summary.body, summary.source, summary.target]) {
    assert.ok(!slot.includes(secret) && !raw.includes(secret));
  }
  assert.deepEqual(await store.read(), { ...summary, pending: false });
  assert.equal(await (await openSummaryDraft("other", token)).read(), null);
  assert.equal(await (await openSummaryDraft(pr, randomBytes(32).toString("base64url"))).read(), null);
  items.set(slot, items.get(inlineSlot));
  await assert.rejects(store.read());
  store.clear();
  assert.deepEqual(await inline.read(), { ...draft, pending: false });
  await store.save({ ...summary, pending: true });
  inline.clear();
  assert.deepEqual(await (await openSummaryDraft(pr, token)).read(), { ...summary, pending: true });
  assert.deepEqual([...items.keys()], [slot]);
});

test("summary accepts 100000 UTF-8 bytes, both OID widths and ordinary mentions of commands", async (t) => {
  tab(t);
  const store = await openSummaryDraft(pr, token);
  for (const body of ["😀".repeat(25000), "\u0001".repeat(100000), " /hold\nPlease check. "]) {
    const value = { ...summary, source: "1".repeat(64), target: "2".repeat(64), body, revision: 0, pending: false };
    await store.save(value);
    assert.deepEqual(await store.read(), value);
  }
});

test("summary rejects invalid fields and actions on save and authenticated read", async (t) => {
  const items = tab(t);
  const store = await openSummaryDraft(pr, token);
  await store.save({ ...summary, pending: true });
  const [[slot, raw]] = items;
  const invalid = [
    { source: "a" }, { source: "z".repeat(40) }, { target: "b".repeat(64) }, { target: null },
    { revision: -1 }, { revision: 1.25 }, { revision: "3" }, { revision: 2 ** 53 },
    ...[null, 1, "true", {}].map((pending) => ({ pending })),
    ...["approve", "request_changes", "comment", "merge"].map((decision) => ({ decision })),
    { command: "/hold" }, { command: null },
    ...["", "\t \r\n　", "\u0085", null, 1, "a\0b", "\ud800", "\udc00", "😀".repeat(25000) + "x",
      ...["/hold", "/unhold", "/retest"].flatMap((cmd) => [cmd, ` \t${cmd}\r\n `, `\u0085${cmd}　`]),
    ].map((body) => ({ body })),
  ];
  for (const fields of [...invalid, { pending: undefined }, { command: undefined }, { decision: undefined }]) {
    await assert.rejects(store.save({ ...summary, ...fields }));
  }
  assert.deepEqual([...items], [[slot, raw]]);
  for (const fields of invalid) {
    const [key, encoded] = v1Record("jewel:summary-draft:v1", { ...summary, ...fields });
    assert.equal(key, slot);
    items.set(key, encoded);
    await assert.rejects(store.read(), /Invalid (review|summary) draft/);
  }
  store.clear();
  assert.equal(await store.read(), null);
});

test("stale summary handles cannot overwrite or remove a pending publication", async (t) => {
  tab(t);
  const a = await openSummaryDraft(pr, token);
  const b = await openSummaryDraft(pr, token);
  const interrupted = a.save(summary);
  b.clear();
  await assert.rejects(interrupted);
  const old = a.save(summary);
  const next = { ...summary, pending: true };
  const current = b.save(next);
  next.pending = false;
  next.body = "/retest";
  await Promise.all([assert.rejects(old), current]);
  assert.throws(() => a.clear());
  await assert.rejects(a.save(summary));
  assert.deepEqual(await a.read(), { ...summary, pending: true });
  const reading = a.read();
  b.clear();
  await assert.rejects(reading);
  assert.equal(await a.read(), null);
});
