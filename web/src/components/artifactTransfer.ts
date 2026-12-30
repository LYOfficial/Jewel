// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError } from "../i18n";
import type { JobArtifact } from "./ArtifactList";
import type { Api } from "./JewelApp";
import { ArtifactSaveError, openArtifactFile, type ArtifactFile } from "./artifactFile";
import { ArtifactCheckpointError, type Checkpoint } from "./artifactCheckpoint";
import { sessionToken } from "./session";

export { ArtifactSaveError, canSaveArtifact } from "./artifactFile";
export const memoryLimit = 32 * 1024 * 1024;
type Progress = (offset: number, phase?: "restoring" | "temporary" | "saved") => void;
export type Transfer = { run(progress: Progress): Promise<void>; cancel(keep?: boolean): void };
type Chunk = { digest: string; offset: number; total_size: number; data: string; complete: boolean };

export function interrupted(error: unknown) {
  return error instanceof ApiError && [0, 408, 429, 502, 503, 504].includes(error.status);
}

function decode(chunk: Chunk, digest: string, size: number, offset: number, length: number) {
  if (
    chunk?.digest !== digest ||
    chunk.total_size !== size ||
    chunk.offset !== offset ||
    chunk.complete !== (offset + length === size) ||
    typeof chunk.data !== "string" ||
    chunk.data.length !== Math.ceil(length / 3) * 4
  )
    throw new Error();
  const raw = atob(chunk.data);
  if (raw.length !== length || btoa(raw) !== chunk.data) throw new Error();
  const bytes = new Uint8Array(length);
  for (let i = 0; i < length; i++) bytes[i] = raw.charCodeAt(i);
  return bytes;
}

export function createTransfer(api: Api, job: string, version: number, item: JobArtifact, checkpoint?: Checkpoint): Transfer {
  const { digest, size } = item;
  const controller = new AbortController();
  const { signal } = controller;
  let token: string | undefined;
  let offset = checkpoint?.bytes ?? 0;
  let restore = offset > 0;
  let temporary = false;
  let running = false;
  let file: ArtifactFile | undefined;
  let memory: Uint8Array<ArrayBuffer> | undefined;

  function check() {
    signal.throwIfAborted();
    if (!token || sessionToken() !== token) throw new Error();
  }

  function cancel(keep = false) {
    if (signal.aborted) return;
    controller.abort();
    if (!keep) checkpoint?.clear();
    memory = undefined;
    file = undefined;
  }

  async function run(progress: Progress) {
    if (running) throw new Error();
    running = true;
    try {
      token ??= sessionToken() ?? undefined;
      check();
      if (!/^[a-f0-9]{64}$/.test(digest) || !Number.isSafeInteger(size) || size < 1 || size > 2 ** 32)
        throw new Error();
      if (checkpoint && (!checkpoint.matches(token ?? null, job, version, item) || size <= memoryLimit || offset >= size))
        throw new ArtifactCheckpointError();
      // Call the picker in the original click, before the first network request.
      if (size > memoryLimit) file ??= await openArtifactFile(digest, size, signal);
      else memory ??= new Uint8Array(size);
      while (offset < size) {
        check();
        const length = Math.min(256 * 1024, size - offset);
        const chunk = await api<Chunk>(
          `/api/v1/jobs/${encodeURIComponent(job)}/artifacts/${digest}?offset=${offset}&length=${length}`,
          { cache: "no-store", signal: AbortSignal.any([signal, AbortSignal.timeout(60000)]) },
          200,
        );
        check();
        const data = decode(chunk, digest, size, offset, length);
        if (file) {
          // Authorize a fresh suffix read before decrypting or writing ANY
          // cached bytes. Rehash the prefix in the new writer, in order.
          if (restore) {
            const writer = file;
            if (!checkpoint || checkpoint.bytes !== offset) throw new ArtifactCheckpointError();
            await checkpoint.replay(async (bytes, at) => {
              await writer.write(bytes, at);
              progress(at + bytes.length, "restoring");
            }, check);
            restore = false;
          }
          await file.write(data, offset);
          check();
          if (checkpoint) {
            try {
              await checkpoint.append(data, offset, check);
            } catch {
              check();
              // A full browser cache need not interrupt a healthy file save.
              checkpoint.clear();
              checkpoint = undefined;
              temporary = true;
            }
          }
        } else memory!.set(data, offset);
        check();
        offset += length;
        progress(offset, temporary ? "temporary" : checkpoint?.bytes ? "saved" : undefined);
      }
      check();
      if (file) {
        await file.finish();
        check();
      } else {
        const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", memory!));
        check();
        if (Array.from(hash, (b) => b.toString(16).padStart(2, "0")).join("") !== digest) throw new Error();
        const link = document.createElement("a");
        link.href = URL.createObjectURL(new Blob([memory!], { type: "application/octet-stream" }));
        link.download = `jewel-${digest}.bin`;
        window.setTimeout(() => URL.revokeObjectURL(link.href), 1000);
        link.click();
      }
      cancel();
    } catch (error) {
      // Only a temporary read failure can resume with the same writer and digest state.
      if (!interrupted(error)) {
        const diskError = error instanceof ArtifactSaveError || (error instanceof DOMException && error.name === "AbortError");
        cancel(diskError);
      }
      throw error;
    } finally {
      running = false;
    }
  }
  return { run, cancel };
}
