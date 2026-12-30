// SPDX-License-Identifier: GPL-3.0-or-later
// Offline reader and the exact v1 byte layout are in scripts/read_checkpoint.py.
const encoder = new TextEncoder();
const magic = encoder.encode("Jewel checkpoint v1\n");
const iterations = 600000;
const limit = 32 * 1024 * 1024;
export const filenames = ["plan.md", "manifest.json", "usage.json", "tools.ndjson", "transcript.ndjson"] as const;
export type Replay = { run_id: string; commit: string; files: Record<string, string> };

export function validPassphrase(input: string) {
  // No normalization or trimming before key derivation. Reject lone UTF-16
  // surrogates rather than silently deriving a key for replacement characters.
  return input.length <= 512 && [...input].length <= 256 && [...input.trim()].length >= 12 &&
    !/[\u0000-\u001f\u007f\ud800-\udfff]/u.test(input);
}

export function matchesCopy(value: Replay, selected: Replay) {
  return value?.run_id === selected.run_id && value.commit === selected.commit &&
    !!value.files && Object.keys(value.files).length === filenames.length &&
    filenames.every((name) => value.files[name] === selected.files[name]);
}

// Only the five already-validated replay files are portable. Never include
// session data, the rest of a Run response, or another page's history.
export async function sealReplay(selected: Replay, passphrase: string, signal: AbortSignal) {
  signal.throwIfAborted();
  const { run_id, commit, files } = selected;
  if (!validPassphrase(passphrase) || !/^[a-zA-Z0-9_-]{1,128}$/.test(run_id) ||
      !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(commit) ||
      !files || Object.keys(files).length !== filenames.length ||
      !filenames.every((name) => typeof files[name] === "string" && encoder.encode(files[name]).length <= 4194304))
    throw new Error("Invalid checkpoint copy");
  const data = encoder.encode(JSON.stringify({ run_id, commit, files: Object.fromEntries(filenames.map((name) => [name, files[name]])) }));
  const secret = encoder.encode(passphrase);
  try {
    if (data.length > limit) throw new Error("Checkpoint copy too large");
    const salt = crypto.getRandomValues(new Uint8Array(16));
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const header = new Uint8Array([...magic, ...salt, ...iv]);
    const material = await crypto.subtle.importKey("raw", secret, "PBKDF2", false, ["deriveKey"]);
    const key = await crypto.subtle.deriveKey(
      { name: "PBKDF2", hash: "SHA-256", salt, iterations }, material, { name: "AES-GCM", length: 256 }, false, ["encrypt"],
    );
    signal.throwIfAborted();
    const body = await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData: header, tagLength: 128 }, key, data);
    signal.throwIfAborted();
    return new Blob([header, body], { type: "application/octet-stream" });
  } finally {
    secret.fill(0);
    data.fill(0);
  }
}
