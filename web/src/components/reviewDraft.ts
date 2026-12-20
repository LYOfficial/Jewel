// SPDX-License-Identifier: GPL-3.0-or-later
import type { Anchor, Annotation } from "./ReviewDiff";

export type ReviewDraft = {
  source: string;
  target: string;
  revision: number;
  anchor: Anchor;
  body: string;
  severity: Annotation["severity"] | "";
  suggestion: string;
  pending?: boolean;
};

export type SummaryDraft = {
  source: string;
  target: string;
  revision: number;
  body: string;
  pending?: boolean;
};

const lifetime = 24 * 60 * 60 * 1000;
const oid = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/;
const encoder = new TextEncoder();
// JSON escaping can expand each input byte to six bytes. Bound work before atob/JSON.parse.
const maxEncoded = 4 * Math.ceil((6 * (100000 + 2000 + 4096) + 1024) / 3);
const writes = new Map<string, symbol>();

function text(s: string, limit: number) {
  // TextEncoder replaces unpaired surrogates, which would make distinct PR IDs collide.
  return typeof s === "string" && s.length <= limit && !/[\0\ud800-\udfff]/u.test(s) && encoder.encode(s).length <= limit;
}

// Snapshot just the fields we persist before any await, both on save and after decryption.
function checkedFields(value: SummaryDraft) {
  const { source, target, revision, body } = value;
  const pending = "pending" in value ? value.pending : false;
  if (
    typeof source !== "string" ||
    !oid.test(source) ||
    typeof target !== "string" ||
    !oid.test(target) ||
    source.length !== target.length ||
    !Number.isSafeInteger(revision) ||
    revision < 0 ||
    !text(body, 100000) ||
    typeof pending !== "boolean"
  )
    throw new Error("Invalid review draft");
  return { source, target, revision, body, pending };
}

function checkedSummary(value: SummaryDraft): SummaryDraft {
  const draft = checkedFields(value);
  // Rust str::trim also treats NEXT LINE (U+0085) as whitespace. Preserve the original body.
  const trimmed = draft.body.replace(/\u0085/g, " ").trim();
  if (!trimmed || ["/hold", "/unhold", "/retest"].includes(trimmed) || "decision" in value || "command" in value)
    throw new Error("Invalid summary draft");
  return draft;
}

function checkedReview(value: ReviewDraft): ReviewDraft {
  const { source, target, revision, body, pending } = checkedFields(value);
  const { anchor, severity, suggestion } = value;
  const { path, side, line } = anchor;
  if (
    !text(path, 4096) ||
    !path.trim() ||
    /[\\\r\n]|^[a-z]:\//i.test(path) ||
    path.split("/").some((p) => !p || p === "." || p === "..") ||
    (side !== "source" && side !== "target") ||
    !Number.isSafeInteger(line) ||
    line < 1 ||
    line > 0xffffffff ||
    !text(suggestion, 2000) ||
    (!body.trim() && !suggestion.trim()) ||
    !["", "info", "warning", "error", "critical"].includes(severity)
  )
    throw new Error("Invalid review draft");
  return { source, target, revision, anchor: { path, side, line }, body, severity, suggestion, pending };
}

function fresh(saved: number) {
  const age = Date.now() - saved;
  if (!Number.isSafeInteger(saved) || saved < 0 || !Number.isSafeInteger(age) || age < 0 || age >= lifetime)
    throw new Error("Invalid or expired review draft");
}

function encode(bytes: Uint8Array) {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  return btoa(binary);
}

export function openReviewDraft(pr: string, token: string) {
  return openDraft(pr, token, "jewel:review-draft:v1", checkedReview);
}

export function openSummaryDraft(pr: string, token: string) {
  return openDraft(pr, token, "jewel:summary-draft:v1", checkedSummary);
}

async function openDraft<T>(pr: string, token: string, domain: string, checked: (value: T) => T): Promise<{
  read: () => Promise<T | null>;
  save: (v: T) => Promise<void>;
  clear: () => void;
}> {
  // Jewel issues 32 random bytes as unpadded base64url session tokens.
  if (!text(pr, 256) || !pr.trim() || typeof token !== "string" || !/^[\w-]{43}$/.test(token))
    throw new Error("Invalid review draft session");
  const storage = globalThis.sessionStorage;
  const crypto = globalThis.crypto;
  if (
    typeof storage?.getItem !== "function" ||
    typeof storage.setItem !== "function" ||
    typeof storage.removeItem !== "function" ||
    !crypto?.subtle ||
    typeof crypto.getRandomValues !== "function"
  )
    throw new Error("Review draft storage unavailable");

  const { subtle } = crypto;
  const input = await subtle.importKey("raw", encoder.encode(token), "HKDF", false, ["deriveBits", "deriveKey"]);
  const params = (purpose: string) => ({
    name: "HKDF",
    hash: "SHA-256",
    salt: encoder.encode(domain),
    info: encoder.encode(`${purpose}:${pr}`),
  });
  const [id, key] = await Promise.all([
    subtle.deriveBits(params("slot"), input, 256),
    subtle.deriveKey(params("key"), input, { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]),
  ]);
  const slot = `${domain}:${encode(new Uint8Array(id))}`;
  const additionalData = encoder.encode(slot);
  let observed = storage.getItem(slot);

  // A delayed action on an older handle must not overwrite or clear a newer draft.
  function unchanged(expected: string | null) {
    if (storage.getItem(slot) !== expected) throw new Error("Review draft changed");
  }

  return {
    async read() {
      const raw = storage.getItem(slot);
      observed = raw; // Allow explicit clear even when decoding or authentication fails.
      if (raw === null) return null;
      if (raw.length < 40 || raw.length > maxEncoded) throw new Error("Invalid review draft size");
      const binary = atob(raw);
      if (btoa(binary) !== raw) throw new Error("Invalid review draft encoding");
      const bytes = Uint8Array.from(binary, (c) => c.charCodeAt(0));
      const plain = await subtle.decrypt(
        { name: "AES-GCM", iv: bytes.subarray(0, 12), additionalData },
        key,
        bytes.subarray(12),
      );
      unchanged(raw);
      const { saved, draft } = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(plain));
      fresh(saved);
      return checked(draft);
    },
    async save(value) {
      const saved = Date.now();
      const plain = encoder.encode(JSON.stringify({ saved, draft: checked(value) }));
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const expected = observed;
      unchanged(expected);
      // Shared across handles. Only the latest outstanding save may commit, even
      // if clear() removed an already empty slot while encryption was pending.
      const operation = Symbol();
      writes.set(slot, operation);
      try {
        const encrypted = await subtle.encrypt({ name: "AES-GCM", iv, additionalData }, key, plain);
        const bytes = new Uint8Array(iv.length + encrypted.byteLength);
        bytes.set(iv);
        bytes.set(new Uint8Array(encrypted), iv.length);
        const raw = encode(bytes);
        fresh(saved);
        if (writes.get(slot) !== operation) throw new Error("Review draft save superseded");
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
