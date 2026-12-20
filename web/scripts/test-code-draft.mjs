// SPDX-License-Identifier: GPL-3.0-or-later
// Run from web/: node --experimental-strip-types --test scripts/test-code-draft.mjs
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import test from "node:test";
import { openCodeDraft } from "../src/components/codeDraft.ts";

const repository = "ed863c23-4b83-4dda-84dc-1068802550ce";
const branch = "feature/编辑";
const path = "src/café.ts";
const token = randomBytes(32).toString("base64url");
const draft = { oid: "a".repeat(40), mode: "100644", text: "\ufeff// 草稿\r\n  let secret = 1;  \r\n" };
const open = () => openCodeDraft(repository, branch, path, token);
const limit = 256 * 1024;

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

test("one opaque slot, fresh IV, exact CRLF and pending state across reopen", async (t) => {
  const items = tab(t);
  const store = await open();
  assert.equal(await store.read(), null);
  await store.save(draft);
  const [[slot, first]] = items;
  assert.match(slot, /^jewel:code-draft:v1:/);
  for (const secret of [repository, branch, path, token, draft.oid, "let secret"]) {
    assert.ok(!slot.includes(secret) && !first.includes(secret));
  }
  assert.deepEqual(await (await open()).read(), { ...draft, pending: false });
  await store.save(draft);
  assert.notEqual(items.get(slot).slice(0, 16), first.slice(0, 16));
  for (const pending of [true, false]) {
    await store.save({ ...draft, pending });
    assert.deepEqual(await (await open()).read(), { ...draft, pending });
  }
  assert.equal(items.size, 1);
  store.clear();
  assert.equal(items.size, 0);
  assert.equal(await store.read(), null);
});

test("exact session and repository/branch/path tuple isolate even copied ciphertext", async (t) => {
  const items = tab(t);
  const store = await open();
  await store.save(draft);
  const [[slot, raw]] = items;
  for (const args of [
    [repository.toUpperCase(), branch, path, token],
    [repository, branch.toUpperCase(), path, token],
    [repository, branch, path.toUpperCase(), token],
    [repository, branch, path.normalize("NFD"), token],
    [repository, branch, path + " ", token],
    [repository, "feature", "编辑/" + path, token],
    [repository, branch, path, randomBytes(32).toString("base64url")],
  ]) {
    const other = await openCodeDraft(...args);
    assert.equal(await other.read(), null);
    await other.save(draft);
    const next = [...items.keys()].find((k) => k !== slot);
    assert.ok(next);
    items.set(next, raw);
    await assert.rejects(other.read());
    other.clear();
    assert.deepEqual([...items], [[slot, raw]]);
  }
});

test("long Unicode scopes round trip up to the byte limits", async (t) => {
  tab(t);
  const args = ["é".repeat(128), "é".repeat(2048), "😀".repeat(1024), token];
  const store = await openCodeDraft(...args);
  await store.save(draft);
  assert.deepEqual(await (await openCodeDraft(...args)).read(), { ...draft, pending: false });
});

test("empty files, both object ID widths and modes, 256 KiB UTF-8 including worst JSON expansion", async (t) => {
  tab(t);
  const store = await open();
  for (const text of ["", " \t\r\n", "😀".repeat(limit / 4), "\u0001".repeat(limit)]) {
    const value = { oid: "1".repeat(64), mode: "100755", text, pending: true };
    await store.save(value);
    const restored = await (await open()).read();
    assert.deepEqual(restored, value);
  }
});

test("invalid fields and extra commit data cannot overwrite a saved draft", async (t) => {
  const items = tab(t);
  const store = await open();
  await store.save(draft);
  const before = [...items];
  for (const fields of [
    { oid: "abc" }, { oid: "a".repeat(41) }, { oid: "A".repeat(40) }, { oid: [draft.oid] },
    { mode: "120000" }, { mode: "040000" }, { mode: 100644 }, { mode: null },
    { text: null }, { text: 0 }, { text: "a\0b" }, { text: "\ud800" }, { text: "\udfff" },
    { text: "😀".repeat(limit / 4) + "a" }, { text: "a".repeat(limit + 1) },
    ...[undefined, null, "false", 1, {}].map((pending) => ({ pending })),
    { message: "do not include this" }, { path }, { toJSON: () => draft },
  ]) await assert.rejects(store.save({ ...draft, ...fields }));
  for (const invalid of [null, [], {}, Object.create(draft)]) await assert.rejects(store.save(invalid));
  assert.deepEqual([...items], before);
});

test("future and expired drafts fail closed at exactly 24 hours and remain discardable", async (t) => {
  const items = tab(t);
  const saved = Date.now();
  const day = 86400000;
  const clock = t.mock.method(Date, "now", () => saved);
  const store = await open();
  await store.save(draft);
  clock.mock.mockImplementation(() => saved + day - 1);
  assert.ok(await store.read());
  for (const delta of [-1, day, day + 1]) {
    clock.mock.mockImplementation(() => saved + delta);
    await assert.rejects(store.read());
    assert.equal(items.size, 1);
  }
  store.clear();
  assert.equal(await store.read(), null);
});

test("oversized, malformed, truncated or modified records require explicit clear", async (t) => {
  const items = tab(t);
  const store = await open();
  await store.save(draft);
  const [[slot, raw]] = items;
  const changed = Buffer.from(raw, "base64");
  changed[16] ^= 1;
  for (const bad of ["", "a".repeat(2200000), "!".repeat(80), raw + "\n", raw.slice(0, -4), changed.toString("base64")]) {
    items.set(slot, bad);
    await assert.rejects(store.read());
    assert.equal(items.get(slot), bad);
    store.clear();
    assert.equal(await store.read(), null);
  }
});

test("decrypted data is validated again; pending defaults only when absent", async (t) => {
  tab(t);
  const store = await open();
  await store.save(draft);
  const saved = Date.now();
  let payload = { saved, draft };
  t.mock.method(crypto.subtle, "decrypt", async () => new TextEncoder().encode(JSON.stringify(payload)).buffer);
  assert.deepEqual(await store.read(), { ...draft, pending: false });
  for (const fields of [
    { oid: "invalid" }, { mode: "160000" }, { text: "\0" }, { text: "é".repeat(limit / 2 + 1) },
    { pending: null }, { pending: "true" }, { message: "commit" },
  ]) {
    payload = { saved, draft: { ...draft, ...fields } };
    await assert.rejects(store.read());
  }
  for (payload of [null, { draft }, { saved }, { saved: String(saved), draft }, { saved, draft, extra: true }]) {
    await assert.rejects(store.read());
  }
});

test("concurrent saves, stale handles, reads and clears cannot restore older content", async (t) => {
  tab(t);
  const a = await open();
  const b = await open();
  const interrupted = a.save(draft);
  b.clear();
  await assert.rejects(interrupted);
  assert.equal(await a.read(), null);
  const next = { ...draft, pending: true };
  const old = a.save(draft);
  const current = b.save(next);
  next.text = "late change";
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

test("invalid scope, branch, file or session is rejected before writing", async (t) => {
  const items = tab(t);
  for (const bad of [null, 1, "", " ", "x\0", "\ud800", "x\n"]) {
    await assert.rejects(openCodeDraft(bad, branch, path, token));
    await assert.rejects(openCodeDraft(repository, bad, path, token));
    await assert.rejects(openCodeDraft(repository, branch, bad, token));
  }
  await assert.rejects(openCodeDraft("é".repeat(129), branch, path, token));
  for (const bad of ["a//b", "a..b", "a/.b", "a.lock", "a b", "a:b", "a@{b", "x\\y", "é".repeat(2049)])
    await assert.rejects(openCodeDraft(repository, bad, path, token));
  for (const bad of ["/a", "a/", "a//b", "a/./b", "../a", "C:/a", "a\\b", ".git/config", "é".repeat(2049)])
    await assert.rejects(openCodeDraft(repository, branch, bad, token));
  for (const bad of [null, "short", " ".repeat(43), token + "="])
    await assert.rejects(openCodeDraft(repository, branch, path, bad));
  assert.equal(items.size, 0);
});

test("blocked storage or missing Web Crypto fails without a plaintext fallback", async (t) => {
  const items = tab(t);
  const store = await open();
  await store.save(draft);
  const before = [...items];
  const denied = () => { throw new Error("denied"); };
  sessionStorage.setItem = denied;
  await assert.rejects(store.save({ ...draft, text: "replacement" }), /denied/);
  sessionStorage.removeItem = denied;
  assert.throws(() => store.clear(), /denied/);
  sessionStorage.getItem = denied;
  await assert.rejects(store.read(), /denied/);
  await assert.rejects(open(), /denied/);
  assert.deepEqual([...items], before);
  replace(t, "crypto", undefined);
  await assert.rejects(open(), /unavailable/);
});

test("no sessionStorage means no draft handle", async (t) => {
  replace(t, "sessionStorage", undefined);
  await assert.rejects(open(), /unavailable/);
});
