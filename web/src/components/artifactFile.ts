// SPDX-License-Identifier: GPL-3.0-or-later
import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";

export type ArtifactFile = {
  write(bytes: Uint8Array<ArrayBuffer>, offset: number): Promise<void>;
  finish(): Promise<void>;
  abort(): void;
};

export class ArtifactSaveError extends Error {
  name = "ArtifactSaveError";
}

type PickerWindow = Window & {
  showSaveFilePicker?: (options: { suggestedName: string }) => Promise<FileSystemFileHandle>;
};

function savePicker() {
  if (typeof window === "undefined" || window.isSecureContext !== true) return;
  const picker = (window as PickerWindow).showSaveFilePicker;
  if (typeof picker === "function") return picker.bind(window);
}

export function canSaveArtifact(): boolean {
  return !!savePicker();
}

function cancelled() {
  return new DOMException("", "AbortError");
}

async function discard(stream: FileSystemWritableFileStream) {
  try {
    await stream.abort();
  } catch {
    // A failed or already closing stream may no longer accept abort().
  }
}

export async function openArtifactFile(digest: string, size: number, signal: AbortSignal): Promise<ArtifactFile> {
  if (
    typeof digest !== "string" ||
    !/^[a-f0-9]{64}$/.test(digest) ||
    !Number.isSafeInteger(size) ||
    size <= 32 * 1024 * 1024 ||
    size > 2 ** 32
  )
    throw new Error();
  if (signal.aborted) throw cancelled();
  const pick = savePicker();
  if (!pick) throw new ArtifactSaveError();

  const hash = sha256.create();
  let stream: FileSystemWritableFileStream | undefined;
  let interrupt: (() => void) | undefined;
  let stopped = false;
  let busy = false;
  let written = 0;

  function abort() {
    if (stopped) return;
    stopped = true;
    signal.removeEventListener("abort", abort);
    interrupt?.();
    hash.destroy();
    if (stream) void discard(stream);
    stream = undefined;
  }

  // Keep only the current operation's cancellation callback, even for a 4 GiB file.
  async function disk<T>(action: () => Promise<T>, picking = false): Promise<T> {
    try {
      return await new Promise<T>((resolve, reject) => {
        interrupt = () => reject(cancelled());
        Promise.resolve(action()).then(resolve, reject);
      });
    } catch (error) {
      if (stopped || (picking && error instanceof DOMException && error.name === "AbortError")) throw cancelled();
      throw new ArtifactSaveError();
    } finally {
      interrupt = undefined;
    }
  }

  function checkActive() {
    if (stopped || signal.aborted) throw cancelled();
  }

  signal.addEventListener("abort", abort, { once: true });
  try {
    // Invoke the picker in the original user gesture, before yielding to any await.
    const handle = await disk(() => pick({ suggestedName: `jewel-${digest}.bin` }), true);
    checkActive();
    await disk(async () => {
      const opened = await handle.createWritable({ keepExistingData: false });
      if (stopped) void discard(opened);
      else stream = opened;
    });
    checkActive();
  } catch (error) {
    abort();
    throw error;
  }

  function begin() {
    if (busy || stopped || signal.aborted) throw new Error();
    busy = true;
  }

  return {
    abort,
    async write(bytes, offset) {
      try {
        begin();
        const length = Math.min(256 * 1024, size - written);
        if (offset !== written || !length || !(bytes instanceof Uint8Array) || bytes.byteLength !== length)
          throw new Error();
        // Hash and write the same bounded snapshot, even if the caller reuses its buffer.
        const chunk = new Uint8Array(bytes);
        hash.update(chunk);
        await disk(() => stream!.write(chunk));
        checkActive();
        written += length;
        busy = false;
      } catch (error) {
        abort();
        throw error;
      }
    },
    async finish() {
      try {
        begin();
        if (written !== size || bytesToHex(hash.digest()) !== digest) throw new Error();
        await disk(() => stream!.close());
        checkActive();
        stopped = true;
        signal.removeEventListener("abort", abort);
        stream = undefined;
      } catch (error) {
        abort();
        throw error;
      }
    },
  };
}
