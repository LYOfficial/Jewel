// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useRef, useState } from "react";
import { ApiError, useLanguage, type Message } from "../i18n";
import type { Api } from "./JewelApp";
import { sessionToken } from "./session";
import { Icon } from "./Icon";

export type JobArtifact = {
  digest: string;
  size: number;
  media_type: string;
  retention_until: string;
  created_at: string;
};
type Chunk = { digest: string; offset: number; total_size: number; data: string; complete: boolean };
type Transfer = { digest: string; bytes: Uint8Array<ArrayBuffer>; offset: number; controller: AbortController };
type Progress = { digest: string; offset: number; message?: Message };

// Web Crypto needs a contiguous input. Keep only one bounded transfer, in memory,
// and never expose even a partial Blob to the browser before the hash matches.
const limit = 32 * 1024 * 1024;

function append(transfer: Transfer, chunk: Chunk, length: number) {
  const { bytes, offset, digest } = transfer;
  if (
    chunk?.digest !== digest ||
    chunk.total_size !== bytes.length ||
    chunk.offset !== offset ||
    chunk.complete !== (offset + length === bytes.length) ||
    typeof chunk.data !== "string" ||
    chunk.data.length !== Math.ceil(length / 3) * 4
  )
    throw new Error();
  const raw = atob(chunk.data);
  if (raw.length !== length || btoa(raw) !== chunk.data) throw new Error();
  for (let i = 0; i < length; i++) bytes[offset + i] = raw.charCodeAt(i);
  transfer.offset += length;
}

export default function ArtifactList({ api, job, items }: { api: Api; job: string; items: JobArtifact[] }) {
  const { tr, time } = useLanguage();
  const current = useRef<Transfer | null>(null);
  const [progress, show] = useState<Progress>();

  function discard() {
    current.current?.controller.abort();
    current.current = null;
  }
  function cancel() {
    discard();
    show(undefined);
  }
  useEffect(() => {
    function changed(event: StorageEvent) {
      if (!event.key || event.key === "jewel_token") cancel();
    }
    window.addEventListener("storage", changed);
    return () => {
      window.removeEventListener("storage", changed);
      discard();
    };
  }, []);

  async function download({ digest, size }: JobArtifact) {
    if (current.current && (current.current.digest !== digest || progress?.message !== "artifactInterrupted")) return;
    const transfer = current.current ?? {
      digest,
      bytes: new Uint8Array(size),
      offset: 0,
      controller: new AbortController(),
    };
    current.current = transfer;
    const { signal } = transfer.controller;
    show({ digest, offset: transfer.offset });
    try {
      const token = sessionToken();
      while (transfer.offset < size) {
        const length = Math.min(256 * 1024, size - transfer.offset);
        const chunk = await api<Chunk>(
          `/api/v1/jobs/${encodeURIComponent(job)}/artifacts/${digest}?offset=${transfer.offset}&length=${length}`,
          { cache: "no-store", signal: AbortSignal.any([signal, AbortSignal.timeout(60000)]) },
          200,
        );
        signal.throwIfAborted();
        append(transfer, chunk, length);
        show({ digest, offset: transfer.offset });
      }
      const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", transfer.bytes));
      signal.throwIfAborted();
      if (sessionToken() !== token || Array.from(hash, (b) => b.toString(16).padStart(2, "0")).join("") !== digest)
        throw new Error();
      const link = document.createElement("a");
      link.href = URL.createObjectURL(new Blob([transfer.bytes], { type: "application/octet-stream" }));
      link.download = `jewel-${digest}.bin`;
      window.setTimeout(() => URL.revokeObjectURL(link.href), 1000);
      link.click();
      current.current = null;
      show({ digest, offset: size, message: "artifactVerified" });
    } catch (error) {
      if (signal.aborted) return;
      if (error instanceof ApiError && [0, 408, 429, 502, 503, 504].includes(error.status)) {
        show({ digest, offset: transfer.offset, message: "artifactInterrupted" });
      } else {
        discard();
        show({
          digest,
          offset: 0,
          message: error instanceof ApiError ? "couldNotLoadDataTryAgain" : "artifactInvalid",
        });
      }
    }
  }

  const busy = progress && (!progress.message || progress.message === "artifactInterrupted");
  const button = "j-btn j-btn-sm max-[820px]:min-h-11";
  return (
    <ul className="mt-1 divide-y divide-[var(--line2)]">
      {items.map((item) => {
        const state = progress?.digest === item.digest ? progress : undefined;
        const active = busy && state;
        const ok = state?.message === "artifactVerified";
        return (
          <li className="flex flex-wrap items-center gap-2 py-2" key={item.digest}>
            <div className="min-w-0 flex-1 basis-36">
              <code title={item.digest}>{item.digest.slice(0, 12)}…</code>
              <span className="ml-2 break-all">{item.media_type}</span>
              <p className="j-muted mt-1">
                {Math.ceil(item.size / 1024)} {tr("retentionUntil")} {time(item.retention_until)}
              </p>
            </div>
            {item.size > limit || !crypto.subtle ? (
              <p className="j-muted basis-full">{tr("artifactLimit")}</p>
            ) : (
              <div className="flex flex-wrap items-center gap-2">
                {active && (
                  <>
                    <progress
                      className="w-20 accent-[var(--brand)]"
                      aria-label={tr("artifactDownload")}
                      value={state.offset}
                      max={item.size}
                    />
                    {Math.floor((100 * state.offset) / item.size)}%
                  </>
                )}
                {(!active || state.message) && (
                  <button className={button} disabled={busy && !active} onClick={() => void download(item)}>
                    {tr(active ? "resume" : state?.message && !ok ? "retry" : "artifactDownload")}
                  </button>
                )}
                {active && (
                  <button className={button} onClick={cancel}>
                    {tr("cancel")}
                  </button>
                )}
              </div>
            )}
            {state?.message && (
              <p
                role={ok ? "status" : "alert"}
                className={`basis-full ${ok ? "text-[var(--ok)]" : "text-[var(--warn)]"}`}
              >
                <Icon name={ok ? "check" : "alert"} size={14} /> {tr(state.message)}
              </p>
            )}
          </li>
        );
      })}
    </ul>
  );
}
