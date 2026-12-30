// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { test } from "node:test";
import { openArtifactCheckpoint } from "../src/components/artifactCheckpoint.ts";

const token = "m".repeat(43);
const job = "private-build";
const item = { digest: "d".repeat(64), size: 2 ** 32, created_at: "2026-12-30 09:00:00" };
const block = 256 * 1024;
const first = new Uint8Array(block).fill(65);
const second = new Uint8Array(block).fill(66);
const check = () => {};

function setup(t) {
  sessionStorage.clear();
  t.after(() => sessionStorage.clear());
  const chunks = new Map();
  const store = {
    async get(address) { return chunks.get(JSON.stringify(address)); },
    async put(address, payload) { chunks.set(JSON.stringify(address), payload); },
    async drop(cursor) {
      for (const key of chunks.keys()) if (JSON.parse(key)[1] === cursor.id) chunks.delete(key);
    },
  };
  const open = (auth = token, task = job, file = item, state = 2) => openArtifactCheckpoint(auth, task, state, file, store);
  return { chunks, open, store };
}

test("restore the exact prefix with no plaintext, Login token, job or digest in storage", async (t) => {
  const { open, chunks } = setup(t);
  const saved = await open();
  await saved.append(first, 0, check);
  await saved.append(second, block, check);
  assert.equal(chunks.size, 2);
  assert.equal(sessionStorage.length, 1);
  const slot = sessionStorage.key(0);
  const stored = slot + sessionStorage.getItem(slot) + [...chunks.keys()].join("");
  for (const value of [token, job, item.digest, item.created_at]) assert.ok(!stored.includes(value));
  for (const value of chunks.values()) {
    assert.equal(value.length, 12 + block + 16);
    assert.equal(Buffer.from(value).indexOf(Buffer.from(first.subarray(0, 64))), -1);
  }
  const fresh = await open();
  assert.equal(fresh.bytes, 2 * block);
  const offsets = [];
  await fresh.replay(async (bytes, offset) => {
    offsets.push(offset);
    assert.deepEqual(bytes, offset ? second : first);
  }, check);
  assert.deepEqual(offsets, [0, block]);
  fresh.clear();
  assert.equal(sessionStorage.length, 0);
  assert.equal(chunks.size, 0);
  assert.equal((await open()).bytes, 0);
});

test("a new session, job, version, digest or length cannot select a prior cursor", async (t) => {
  const { open } = setup(t);
  const saved = await open();
  await saved.append(first, 0, check);
  assert.equal(saved.matches(token, job, 2, item), true);
  assert.equal(saved.matches(token, job, 3, item), false);
  assert.equal((await open(token, job, item, 3)).bytes, 0);
  for (const args of [
    ["n".repeat(43), job, item],
    [token, "other", item],
    [token, job, { ...item, created_at: "next" }],
    [token, job, { ...item, digest: "a".repeat(64) }],
    [token, job, { ...item, size: item.size - 1 }],
  ]) {
    assert.equal(saved.matches(args[0], args[1], 2, args[2]), false);
    assert.equal((await open(...args)).bytes, 0);
  }
  await assert.rejects(open("invalid"));
  await assert.rejects(open(token, job, { ...item, size: 32 * 1024 ** 2 }));
  await assert.rejects(open(token, job, { ...item, size: item.size + 1 }));
  assert.equal((await open()).bytes, block);
});

test("require intact ordered chunks before handing any bytes to the writer", async (t) => {
  const { chunks, open } = setup(t);
  const saved = await open();
  await saved.append(first, 0, check);
  await saved.append(second, block, check);
  const [a, b] = [...chunks.keys()];
  const original = chunks.get(a);
  const changed = original.slice();
  changed[52] ^= 1;
  let writes = 0;
  for (const value of [undefined, changed, original.slice(1), chunks.get(b)]) {
    chunks.set(a, value);
    await assert.rejects((await open()).replay(async () => ++writes, check), { name: "ArtifactCheckpointError" });
    assert.equal(writes, 0);
  }
  chunks.set(a, original);
  await assert.rejects(saved.replay(async () => ++writes, () => {
    if (writes) throw new Error("cancel");
  }), /cancel/);
  assert.equal(writes, 1);
});

test("disk errors, stale writers and cancellation cannot advance or erase a newer cursor", async (t) => {
  const { open, store } = setup(t);
  const current = await open();
  const old = await open();
  await current.append(first, 0, check);
  old.clear();
  await assert.rejects(old.append(second, 0, check));
  await assert.rejects(current.append(second, 2 * block, check));
  await assert.rejects(current.append(second.subarray(1), block, check));
  let calls = 0;
  await assert.rejects(current.append(second, block, () => {
    if (++calls === 2) throw new Error("left");
  }), /left/);
  assert.equal((await open()).bytes, block);
  store.put = async () => { throw new Error("quota"); };
  await assert.rejects(current.append(second, block, check), /quota/);
  assert.equal((await open()).bytes, block);
});

test("expired cursors are removed and a saved prefix always excludes the last network block", async (t) => {
  const { chunks, open } = setup(t);
  const file = { ...item, size: 32 * 1024 ** 2 + 1 };
  const current = await open(token, job, file);
  await current.append(first, 0, check);
  const slot = sessionStorage.key(0);
  const raw = sessionStorage.getItem(slot);
  const mark = JSON.parse(raw);
  assert.ok(mark.until <= Date.now() + 24 * 3600 * 1000);
  const now = Date.now;
  t.mock.method(Date, "now", () => now() + 24 * 3600 * 1000 + 1);
  assert.equal((await open(token, job, file)).bytes, 0);
  assert.equal(sessionStorage.length, 0);
  assert.equal(chunks.size, 0);
  t.mock.restoreAll();
  for (const bytes of [0, -block, block + 1, file.size, 2 ** 32]) {
    sessionStorage.setItem(slot, JSON.stringify({ ...mark, bytes }));
    assert.equal((await open(token, job, file)).bytes, 0);
  }
  sessionStorage.setItem(slot, JSON.stringify({ ...mark, bytes: file.size - 1 }));
  const fresh = await open(token, job, file);
  await fresh.append(new Uint8Array([1]), file.size - 1, check);
  assert.equal(chunks.size, 0);
  assert.equal(fresh.bytes, file.size - 1);
});
