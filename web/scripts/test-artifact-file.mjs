// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { ArtifactSaveError, canSaveArtifact, openArtifactFile } from "../src/components/artifactFile.ts";

const chunk = new Uint8Array(256 * 1024).fill(187);
const tail = new Uint8Array([0, 255, 128]);
const limit = 32 * 1024 * 1024;
const size = limit + tail.length;
const expected = createHash("sha256");
for (let offset = 0; offset < limit; offset += chunk.length) expected.update(chunk);
const digest = expected.update(tail).digest("hex");

function fixture(t, overrides = {}) {
  const controller = new AbortController();
  const log = { picks: 0, writes: 0, closes: 0, aborts: 0 };
  const received = createHash("sha256");
  const writer = {
    async write(bytes) {
      assert.ok(bytes.length <= chunk.length);
      log.writes++;
      received.update(bytes);
    },
    async close() { log.closes++; },
    async abort() { log.aborts++; },
    ...overrides,
  };
  globalThis.window = {
    isSecureContext: true,
    async showSaveFilePicker({ suggestedName }) {
      assert.equal(suggestedName, `jewel-${digest}.bin`);
      log.picks++;
      return { async createWritable(options) {
        assert.equal(options.keepExistingData, false);
        return writer;
      } };
    },
  };
  t.after(() => { delete globalThis.window; });
  const open = (length = size, id = digest) => openArtifactFile(id, length, controller.signal);
  return { open, log, controller, received, writer };
}

test("secure picker, size limits and pre-cancellation before requesting access", async (t) => {
  const { open, log, controller } = fixture(t);
  window.isSecureContext = false;
  assert.equal(canSaveArtifact(), false);
  await assert.rejects(open(), ArtifactSaveError);
  window.isSecureContext = true;
  for (const length of [0, limit, limit + 1.5, NaN, 2 ** 32 + 1]) await assert.rejects(open(length));
  await assert.rejects(open(size, digest.toUpperCase()));
  assert.equal(log.picks, 0);
  const pending = open(2 ** 32);
  assert.equal(log.picks, 1);
  const file = await pending;
  controller.abort();
  file.abort();
  await assert.rejects(open(), { name: "AbortError" });
  assert.deepEqual(log, { picks: 1, writes: 0, closes: 0, aborts: 1 });
});

for (const outcome of ["valid", "corrupt", "close failed"]) {
  test(`incremental SHA-256, short tail and one terminal outcome: ${outcome}`, async (t) => {
    const { open, log, received, writer } = fixture(t);
    if (outcome === "close failed") writer.close = async () => { log.closes++; throw new Error("disk"); };
    const file = await open();
    for (let offset = 0; offset < limit; offset += chunk.length) await file.write(chunk, offset);
    const last = tail.slice();
    if (outcome === "corrupt") last[0]++;
    await file.write(last, limit);
    assert.equal(log.writes, 129);
    assert.equal(log.closes, 0);
    if (outcome === "valid") {
      await file.finish();
      assert.equal(received.digest("hex"), digest);
    } else if (outcome === "corrupt") {
      await assert.rejects(file.finish(), (e) => e.constructor === Error);
    } else await assert.rejects(file.finish(), ArtifactSaveError);
    await assert.rejects(file.finish());
    await assert.rejects(file.write(tail, size));
    file.abort();
    assert.equal(log.closes, outcome === "corrupt" ? 0 : 1);
    assert.equal(log.aborts, outcome === "valid" ? 0 : 1);
  });
}

test("out-of-order, short, concurrent and failed writes never commit", async (t) => {
  const { open, log, writer } = fixture(t);
  await assert.rejects((await open()).write(chunk, 1));
  await assert.rejects((await open()).write(tail, 0));
  await assert.rejects((await open()).finish());
  assert.equal(log.writes, 0);
  writer.write = async () => { throw new DOMException("", "NotAllowedError"); };
  await assert.rejects((await open()).write(chunk, 0), ArtifactSaveError);
  const file = await open();
  const held = Promise.withResolvers();
  let snapshot;
  writer.write = (data) => { snapshot = data; return held.promise; };
  const source = chunk.slice();
  const pending = file.write(source, 0);
  source.fill(0);
  assert.deepEqual(snapshot, chunk);
  await Promise.all([assert.rejects(pending, { name: "AbortError" }), assert.rejects(file.write(chunk, 0))]);
  held.resolve();
  assert.equal(log.aborts, 5);
  assert.equal(log.closes, 0);
});

test("picker cancellation and a late stream after cancellation", async (t) => {
  const { open, controller, writer, log } = fixture(t);
  window.showSaveFilePicker = async () => { throw new DOMException("", "AbortError"); };
  await assert.rejects(open(), { name: "AbortError" });
  const creating = Promise.withResolvers();
  const held = Promise.withResolvers();
  window.showSaveFilePicker = async () => ({ createWritable() { creating.resolve(); return held.promise; } });
  const pending = open();
  await creating.promise;
  controller.abort();
  await assert.rejects(pending, { name: "AbortError" });
  held.resolve(writer);
  await held.promise;
  assert.equal(log.aborts, 1);
  assert.equal(log.closes, 0);
});
