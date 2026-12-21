// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, useLanguage, type Message } from "../i18n";
import { ArtifactSaveError, canSaveArtifact, createTransfer, interrupted, memoryLimit, type Transfer } from "./artifactTransfer";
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
type Target = { job: string; digest: string; size: number };
type Attempt = { target: Target; transfer: Transfer; token: string | null; paused: boolean };
type Progress = { target: Target; offset: number; message?: Message };

export default function ArtifactList({ api, job, items }: { api: Api; job: string; items: JobArtifact[] }) {
  const { tr, time } = useLanguage();
  const current = useRef<Attempt | null>(null);
  const [progress, show] = useState<Progress>();
  const target = progress?.target;

  function discard() {
    const attempt = current.current;
    current.current = null;
    attempt?.transfer.cancel();
  }
  function cancel() {
    discard();
    show(undefined);
  }
  useLayoutEffect(() => {
    const file = current.current?.target ?? target;
    if (file && (job !== file.job || !items.some((i) => i.digest === file.digest && i.size === file.size)))
      cancel();
  }, [job, items, target]);

  useLayoutEffect(() => {
    function changed(event: StorageEvent) {
      if (event.key === null || event.key === "jewel_token") cancel();
    }
    function recheck() {
      const attempt = current.current;
      if (!attempt) return;
      try {
        // A native file picker can hide the tab without leaving the job.
        if (attempt.token !== sessionToken()) cancel();
      } catch {
        cancel();
      }
    }
    window.addEventListener("storage", changed);
    window.addEventListener("pagehide", cancel);
    window.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", recheck);
    return () => {
      window.removeEventListener("storage", changed);
      window.removeEventListener("pagehide", cancel);
      window.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", recheck);
      discard();
    };
  }, []);

  async function download(item: JobArtifact) {
    const { digest, size } = item;
    let attempt = current.current;
    if (attempt && (!attempt.paused || attempt.target !== target || attempt.target.digest !== digest)) return;
    const file = attempt?.target ?? { job, digest, size };
    let offset = attempt ? progress?.offset ?? 0 : 0;
    try {
      const token = sessionToken();
      if (attempt && attempt.token !== token) return cancel();
      // A resume reuses the transfer, but only callbacks from the latest run may update the panel.
      const transfer = attempt?.transfer ?? createTransfer(api, job, item);
      const run = { target: file, transfer, token, paused: false };
      current.current = attempt = run;
      show({ target: file, offset });
      await transfer.run((next) => {
        if (current.current !== run || run.paused) return;
        offset = next;
        show({ target: file, offset });
      });
      if (current.current !== attempt) return;
      current.current = null;
      show({ target: file, offset: size, message: "artifactVerified" });
    } catch (error) {
      if (current.current !== attempt) return;
      if (error instanceof DOMException && error.name === "AbortError") return cancel();
      if (attempt && interrupted(error)) {
        attempt.paused = true;
        show({ target: file, offset, message: "artifactInterrupted" });
      } else {
        discard();
        show({
          target: file,
          offset: 0,
          message:
            error instanceof ApiError
              ? "couldNotLoadDataTryAgain"
              : error instanceof ArtifactSaveError
                ? "artifactSaveFailed"
                : "artifactInvalid",
        });
      }
    }
  }

  const busy = progress && (!progress.message || progress.message === "artifactInterrupted");
  const button = "j-btn j-btn-sm min-h-11 min-w-11";
  return (
    <ul className="mt-1 divide-y divide-[var(--line2)]">
      {items.map((item) => {
        const large = item.size > memoryLimit;
        const available = large ? canSaveArtifact() : !!crypto.subtle;
        const action = large ? "artifactSaveLarge" : "artifactDownload";
        const state = target?.digest === item.digest ? progress : undefined;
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
            {!available ? (
              <p className="j-muted basis-full">{tr("artifactLimit")}</p>
            ) : (
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                {active && (
                  <>
                    <progress
                      className="w-20 accent-[var(--brand)]"
                      aria-label={tr(action)}
                      value={state.offset}
                      max={item.size}
                    />
                    {Math.floor((100 * state.offset) / item.size)}%
                  </>
                )}
                {(!active || state.message) && (
                  <button
                    className={button}
                    disabled={busy && !active}
                    onClick={(event) => {
                      if (event.detail < 2) void download(item);
                    }}
                  >
                    {tr(active ? "resume" : state?.message && !ok ? "retry" : action)}
                  </button>
                )}
                {active && (
                  <button
                    className={button}
                    onClick={(event) => {
                      if (event.detail < 2) cancel();
                    }}
                  >
                    {tr("cancel")}
                  </button>
                )}
              </div>
            )}
            {large && available && <p className="j-muted basis-full leading-5">{tr("artifactSaveHint")}</p>}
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
