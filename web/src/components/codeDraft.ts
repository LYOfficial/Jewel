// SPDX-License-Identifier: GPL-3.0-or-later
export type CodeDraft = { oid: string; mode: string; text: string; pending?: boolean };

const domain = "jewel:code-draft:v1";
const lifetime = 24 * 60 * 60 * 1000;
const maxText = 256 * 1024;
// JSON can escape a single byte as six ASCII bytes. Include metadata, IV and tag.
const maxEncoded = 4 * Math.ceil((6 * maxText + 1024) / 3);
const encoder = new TextEncoder();
const writes = new Map<string, symbol>();

function validText(value: string, limit: number) {
  // Reject unpaired surrogates before TextEncoder can replace them with U+FFFD.
  return (
    typeof value === "string" &&
    value.length <= limit &&
    !/[\0\ud800-\udfff]/u.test(value) &&
    encoder.encode(value).length <= limit
  );
}

function validScope(repository: string, branch: string, path: string) {
  return (
    validText(repository, 256) &&
    !!repository.trim() &&
    !/\p{Cc}/u.test(repository) &&
    validText(branch, 4096) &&
    !!branch.trim() &&
    !/[\p{Cc}\\ ~^:?*\[]|\.\.|@\{|\.$/u.test(branch) &&
    !branch.split("/").some((part) => !part || part.startsWith(".") || part.endsWith(".lock")) &&
    validText(path, 4096) &&
    !!path.trim() &&
    !/[\p{Cc}\\]|^[a-z]:\//iu.test(path) &&
    !path.split("/").some((part) => !part || part === "." || part === ".." || part.toLowerCase() === ".git")
  );
}

// Snapshot the editable file only. Never persist the commit form or normalize line endings.
function checked(value: CodeDraft): CodeDraft {
  const { oid, mode, text } = value;
  const pending = Object.hasOwn(value, "pending") ? value.pending : false;
  if (
    Object.getPrototypeOf(value) !== Object.prototype ||
    Object.keys(value).some((field) => !["oid", "mode", "text", "pending"].includes(field)) ||
    !Object.hasOwn(value, "oid") ||
    !Object.hasOwn(value, "mode") ||
    !Object.hasOwn(value, "text") ||
    typeof oid !== "string" ||
    !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(oid) ||
    (mode !== "100644" && mode !== "100755") ||
    !validText(text, maxText) ||
    typeof pending !== "boolean"
  )
    throw new Error("Invalid code draft");
  return { oid, mode, text, pending };
}

function fresh(saved: number) {
  const age = Date.now() - saved;
  if (!Number.isSafeInteger(saved) || saved < 0 || !Number.isSafeInteger(age) || age < 0 || age >= lifetime)
    throw new Error("Invalid or expired code draft");
}

function encode(bytes: Uint8Array) {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  return btoa(binary);
}

export async function openCodeDraft(repository: string, branch: string, path: string, token: string): Promise<{
  read: () => Promise<CodeDraft | null>;
  save: (value: CodeDraft) => Promise<void>;
  clear: () => void;
}> {
  if (!validScope(repository, branch, path) || typeof token !== "string" || !/^[\w-]{43}$/.test(token))
    throw new Error("Invalid code draft session");
  const storage = globalThis.sessionStorage;
  const crypto = globalThis.crypto;
  if (
    typeof storage?.getItem !== "function" ||
    typeof storage.setItem !== "function" ||
    typeof storage.removeItem !== "function" ||
    !crypto?.subtle ||
    typeof crypto.getRandomValues !== "function"
  )
    throw new Error("Code draft storage unavailable");

  // Both branch and path may contain slashes. Keep all three strings exact and unambiguous.
  // Use the tuple as salt since some HKDF implementations limit info to 1024 bytes.
  const salt = encoder.encode(JSON.stringify([domain, repository, branch, path]));
  const { subtle } = crypto;
  const input = await subtle.importKey("raw", encoder.encode(token), "HKDF", false, ["deriveBits", "deriveKey"]);
  const params = (purpose: string) => ({
    name: "HKDF",
    hash: "SHA-256",
    salt,
    info: encoder.encode(purpose),
  });
  const [id, key] = await Promise.all([
    subtle.deriveBits(params("slot"), input, 256),
    subtle.deriveKey(params("key"), input, { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]),
  ]);
  const slot = `${domain}:${encode(new Uint8Array(id))}`;
  const additionalData = encoder.encode(slot);
  let observed = storage.getItem(slot);

  function unchanged(expected: string | null) {
    if (storage.getItem(slot) !== expected) throw new Error("Code draft changed");
  }

  return {
    async read() {
      const raw = storage.getItem(slot);
      observed = raw; // Damaged or expired records can still be explicitly discarded.
      if (raw === null) return null;
      if (raw.length < 40 || raw.length > maxEncoded) throw new Error("Invalid code draft size");
      const binary = atob(raw);
      if (btoa(binary) !== raw) throw new Error("Invalid code draft encoding");
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
      const plain = await subtle.decrypt(
        { name: "AES-GCM", iv: bytes.subarray(0, 12), additionalData },
        key,
        bytes.subarray(12),
      );
      unchanged(raw);
      const record = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(plain));
      if (!Object.hasOwn(record, "saved") || !Object.hasOwn(record, "draft") || Object.keys(record).length !== 2)
        throw new Error("Invalid code draft record");
      fresh(record.saved);
      return checked(record.draft);
    },
    async save(value) {
      const saved = Date.now();
      const plain = encoder.encode(JSON.stringify({ saved, draft: checked(value) }));
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const expected = observed;
      unchanged(expected);
      // A later save or clear on any handle supersedes even a save into an empty slot.
      const operation = Symbol();
      writes.set(slot, operation);
      try {
        const encrypted = await subtle.encrypt({ name: "AES-GCM", iv, additionalData }, key, plain);
        if (writes.get(slot) !== operation) throw new Error("Code draft save superseded");
        const bytes = new Uint8Array(iv.length + encrypted.byteLength);
        bytes.set(iv);
        bytes.set(new Uint8Array(encrypted), iv.length);
        const raw = encode(bytes);
        fresh(saved);
        unchanged(expected);
        storage.setItem(slot, raw);
        observed = raw;
      } finally {
        if (writes.get(slot) === operation) writes.delete(slot);
      }
    },
    clear() {
      unchanged(observed);
      writes.delete(slot);
      storage.removeItem(slot);
      observed = null;
    },
  };
}
