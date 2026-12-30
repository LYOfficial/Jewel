// SPDX-License-Identifier: GPL-3.0-or-later
import assert from "node:assert/strict";
import { createDecipheriv, pbkdf2Sync } from "node:crypto";
import test from "node:test";
import { filenames, matchesCopy, sealReplay, validPassphrase } from "../src/components/checkpointArchive.ts";

const passphrase = "  keep this private ★ 密碼 🍀";
const header = Buffer.from("Jewel checkpoint v1\n");
const selected = {
  run_id: "run-private",
  commit: "e".repeat(40),
  files: Object.fromEntries(filenames.map((name) => [name, "private data · " + name + "\n"])),
};
const signal = new AbortController().signal;

function read(blob, password) {
  const start = header.length + 28;
  assert.deepEqual(blob.subarray(0, header.length), header);
  const salt = blob.subarray(header.length, start - 12);
  const key = pbkdf2Sync(password, salt, 600000, 32, "sha256");
  const decipher = createDecipheriv("aes-256-gcm", key, blob.subarray(start - 12, start));
  decipher.setAAD(blob.subarray(0, start));
  decipher.setAuthTag(blob.subarray(-16));
  const data = Buffer.concat([decipher.update(blob.subarray(start, -16)), decipher.final()]);
  return JSON.parse(data.toString());
}

test("each copy authenticates the selected version, without extra session fields or plaintext identifiers", async () => {
  const extra = { ...selected, ignored: "not part of a checkpoint" };
  const file = await sealReplay(extra, passphrase, signal);
  assert.equal(file.type, "application/octet-stream");
  const bytes = Buffer.from(await file.arrayBuffer());
  assert.deepEqual(read(bytes, passphrase), selected);
  const other = Buffer.from(await (await sealReplay(extra, passphrase, signal)).arrayBuffer());
  assert.notDeepEqual(bytes, other);
  for (const secret of [selected.run_id, selected.commit, passphrase, "private data", ...filenames])
    assert.equal(bytes.includes(secret), false);
  assert.throws(() => read(bytes, passphrase.trim()));
  bytes[bytes.length - 2] ^= 1;
  assert.throws(() => read(bytes, passphrase));
});

test("invalid phrases, cancelled operations and oversized or foreign files cannot be saved", async () => {
  for (const bad of ["12345678901", " 12345678901 ", "a".repeat(257), "水".repeat(12) + "\n", passphrase + "\udabc"]) {
    assert.equal(validPassphrase(bad), false);
    await assert.rejects(sealReplay(selected, bad, signal));
  }
  assert.equal(validPassphrase("🌱".repeat(12)), true);
  assert.equal(validPassphrase("a".repeat(256)), true);
  for (const files of [{ ...selected.files, other: "hidden" }, {}, { ...selected.files, "plan.md": "x".repeat(4194305) }])
    await assert.rejects(sealReplay({ ...selected, files }, passphrase, signal));
  const cancel = new AbortController();
  const pending = sealReplay(selected, passphrase, cancel.signal);
  cancel.abort();
  await assert.rejects(pending, { name: "AbortError" });
  await assert.rejects(sealReplay(selected, passphrase, cancel.signal), { name: "AbortError" });
});

test("the fresh replay must match every file, run and checkpoint", () => {
  assert.equal(matchesCopy(structuredClone(selected), selected), true);
  for (const item of [null, {}, { ...selected, run_id: "other" }, { ...selected, commit: "a".repeat(40) },
    { ...selected, files: { ...selected.files, hidden: "" } }])
    assert.equal(matchesCopy(item, selected), false);
  for (const name of filenames)
    assert.equal(matchesCopy({ ...selected, files: { ...selected.files, [name]: "changed" } }, selected), false);
});
