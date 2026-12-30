// SPDX-License-Identifier: GPL-3.0-or-later
// The tab stores only an opaque lookup key and a cursor. IndexedDB contains
// authenticated ciphertext, never the login token, file handle or hash state.
const domain = "jewel:artifact:v1";
const ttl = 24 * 60 * 60 * 1000;
const block = 256 * 1024;
const encoder = new TextEncoder();
type Cursor = { until: number; id: string; bytes: number };
type BlockKey = [number, string, number];
type BlockStore = {
  get(key: BlockKey): Promise<unknown>;
  put(key: BlockKey, bytes: Uint8Array): Promise<void>;
  drop(cursor: Cursor): Promise<void>;
};

let opening: Promise<IDBDatabase> | undefined;

async function database() {
  opening ??= new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open(domain, 1);
    request.onupgradeneeded = () => request.result.createObjectStore("blocks");
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error());
    request.onsuccess = () => {
      const db = request.result;
      db.onclose = () => { opening = undefined; };
      db.onversionchange = () => {
        db.close();
        opening = undefined;
      };
      // Expiry is first in every key, including orphans from closed tabs.
      db.transaction("blocks", "readwrite").objectStore("blocks").delete(IDBKeyRange.upperBound([Date.now() + 1]));
      resolve(db);
    };
  });
  try {
    return await opening;
  } catch (error) {
    opening = undefined;
    throw error;
  }
}

async function transact<T>(mode: IDBTransactionMode, work: (store: IDBObjectStore) => IDBRequest<T>) {
  const db = await database();
  return new Promise<T>((resolve, reject) => {
    const tx = db.transaction("blocks", mode);
    const result = work(tx.objectStore("blocks"));
    tx.oncomplete = () => resolve(result.result);
    tx.onabort = () => reject(tx.error ?? new Error());
  });
}

const disk: BlockStore = {
  get: (key) => transact("readonly", (store) => store.get(key)),
  async put(key, bytes) {
    await transact("readwrite", (store) => store.put(bytes, key));
  },
  async drop({ until, id }) {
    const range = IDBKeyRange.bound([until, id, 0], [until, id, 2 ** 32]);
    await transact("readwrite", (store) => store.delete(range));
  },
};

function parse(raw: string | null): Cursor | undefined {
  if (!raw || raw.length > 128) return;
  try {
    const record: Cursor = JSON.parse(raw);
    if (
      Number.isSafeInteger(record.until) && record.until > 0 && record.until <= Date.now() + ttl &&
      typeof record.id === "string" && /^[0-9a-f]{32}$/.test(record.id) &&
      Number.isSafeInteger(record.bytes) && record.bytes > 0 && record.bytes < 2 ** 32 && record.bytes % block === 0
    ) return record;
  } catch {
    // A damaged marker is never used to select a range.
  }
}

// Clearing a cursor is synchronous. Encrypted leftovers can also be reclaimed
// by the expiry scan if the page closes while the deletion is in flight.
export function clearArtifactCheckpoints() {
  try {
    for (let i = sessionStorage.length - 1; i >= 0; i--) {
      const slot = sessionStorage.key(i);
      if (!slot?.startsWith(domain + ":")) continue;
      const mark = parse(sessionStorage.getItem(slot));
      sessionStorage.removeItem(slot);
      if (mark) void disk.drop(mark).catch(() => {});
    }
  } catch {
    // Disabled browser storage must never prevent logout.
  }
}

export class ArtifactCheckpointError extends Error {
  name = "ArtifactCheckpointError";
}

export type Checkpoint = Awaited<ReturnType<typeof openArtifactCheckpoint>>;

export async function openArtifactCheckpoint(
  token: string,
  job: string,
  version: number,
  item: { digest: string; size: number; created_at: string },
  store: BlockStore = disk,
) {
  const { digest, size, created_at } = item;
  if (
    !/^[\w-]{43}$/.test(token) || !job || !Number.isSafeInteger(version) || version < 0 ||
    !created_at || !/^[a-f0-9]{64}$/.test(digest) ||
    !Number.isSafeInteger(size) || size <= 32 * 1024 ** 2 || size > 2 ** 32
  ) throw new ArtifactCheckpointError();
  const storage = sessionStorage;
  const salt = encoder.encode(JSON.stringify([domain, job, version, digest, size, created_at]));
  const input = await crypto.subtle.importKey("raw", encoder.encode(token), "HKDF", false, ["deriveBits", "deriveKey"]);
  const params = (purpose: string) => ({ name: "HKDF", hash: "SHA-256", salt, info: encoder.encode(purpose) });
  const [id, key] = await Promise.all([
    crypto.subtle.deriveBits(params("slot"), input, 256),
    crypto.subtle.deriveKey(params("key"), input, { name: "AES-GCM", length: 256 }, false, ["encrypt", "decrypt"]),
  ]);
  const slot = domain + ":" + btoa(String.fromCharCode(...new Uint8Array(id)));
  let observed = storage.getItem(slot);
  let mark = parse(observed);

  function clear() {
    const prior = mark;
    mark = undefined;
    try {
      if (storage.getItem(slot) !== observed) return;
      storage.removeItem(slot);
      observed = null;
      if (prior) void store.drop(prior).catch(() => {});
    } catch {
      // Storage may have been revoked during the transfer.
    }
  }
  if (observed !== null && (!mark || mark.until <= Date.now() || mark.bytes >= size)) clear();

  function unchanged(cursor: Cursor | undefined) {
    if (cursor !== mark || storage.getItem(slot) !== observed || (cursor && cursor.until <= Date.now()))
      throw new ArtifactCheckpointError();
  }

  return {
    get bytes() { return mark?.bytes ?? 0; },
    matches: (session: string | null, selected: string, state: number, file: typeof item) =>
      session === token && selected === job && state === version &&
      file.digest === digest && file.size === size && file.created_at === created_at,
    clear,
    async append(bytes: Uint8Array<ArrayBuffer>, offset: number, check: () => void) {
      const prior = mark;
      unchanged(prior);
      if (offset !== (prior?.bytes ?? 0) || bytes.byteLength !== Math.min(block, size - offset))
        throw new ArtifactCheckpointError();
      // Always obtain the final block from the server on a new attempt.
      if (offset + bytes.byteLength === size) return;
      const next: Cursor = {
        until: prior?.until ?? Date.now() + ttl,
        id: prior?.id ?? crypto.randomUUID().replaceAll("-", ""),
        bytes: offset + block,
      };
      const address: BlockKey = [next.until, next.id, offset];
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const additionalData = encoder.encode(JSON.stringify(address));
      const encrypted = await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData }, key, bytes);
      const payload = new Uint8Array(iv.length + encrypted.byteLength);
      payload.set(iv);
      payload.set(new Uint8Array(encrypted), iv.length);
      check();
      unchanged(prior);
      try {
        await store.put(address, payload);
        check();
        unchanged(prior);
        // Advance only after the IndexedDB transaction has committed.
        const raw = JSON.stringify(next);
        storage.setItem(slot, raw);
        observed = raw;
        mark = next;
      } catch (error) {
        if (!prior) void store.drop(next).catch(() => {});
        throw error;
      }
    },
    async replay(write: (bytes: Uint8Array<ArrayBuffer>, at: number) => Promise<void>, check: () => void) {
      const cursor = mark;
      if (!cursor) throw new ArtifactCheckpointError();
      for (let offset = 0; offset < cursor.bytes; offset += block) {
        check();
        let bytes: ArrayBuffer;
        try {
          unchanged(cursor);
          const address: BlockKey = [cursor.until, cursor.id, offset];
          const payload = await store.get(address);
          if (!(payload instanceof Uint8Array) || payload.length !== 12 + block + 16) throw new Error();
          const additionalData = encoder.encode(JSON.stringify(address));
          const iv = payload.slice(0, 12);
          bytes = await crypto.subtle.decrypt({ name: "AES-GCM", iv, additionalData }, key, payload.slice(12));
          unchanged(cursor);
        } catch {
          throw new ArtifactCheckpointError();
        }
        check();
        await write(new Uint8Array(bytes), offset);
      }
      check();
    },
  };
}
