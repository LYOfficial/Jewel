// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, useLanguage, type Message } from "../i18n";
import { ArtifactSaveError, canSaveArtifact, createTransfer, interrupted, memoryLimit, type Transfer } from "./artifactTransfer";
import type { Api } from "./JewelApp";
import { sessionToken } from "./session";
import { ArtifactCheckpointError, openArtifactCheckpoint, type Checkpoint } from "./artifactCheckpoint";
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
type Progress = { target: Target; offset: number; message?: Message; phase?: "restoring" | "temporary" | "saved" };
type Options = { job: string; items: JobArtifact[]; slots: Map<string, Checkpoint> };

export default function ArtifactList({ api, job, version, items }: {
  api: Api;
  job: string;
  version: number;
  items: JobArtifact[];
}) {
  const { tr, time, locale } = useLanguage();
  const current = useRef<Attempt | null>(null);
  const [progress, show] = useState<Progress>();
  const [options, setOptions] = useState<Options>();
  const [remember, setRemember] = useState<string>();
  const slots = options?.job === job && options.items === items ? options.slots : undefined;
  const target = progress?.target;

  useEffect(() => {
    let stale = false;
    setRemember(undefined);
    const slots = new Map<string, Checkpoint>();
    async function load() {
      if (!canSaveArtifact() || !window.indexedDB || !crypto.subtle) return;
      const token = sessionToken();
      if (!token) return;
      await Promise.all(items.filter((item) => item.size > memoryLimit).map(async (item) => {
        const checkpoint = await openArtifactCheckpoint(token, job, version, item);
        slots.set(item.digest, checkpoint);
      }));
      if (token !== sessionToken()) slots.clear();
    }
    // Private browsing or a deployment token may only permit in-panel saves.
    void load().then(
      () => { if (!stale) setOptions({ job, items, slots }); },
      () => { if (!stale) setOptions({ job, items, slots: new Map() }); },
    );
    return () => { stale = true; };
  }, [job, version, items]);

  function discard(keep = false) {
    const attempt = current.current;
    current.current = null;
    attempt?.transfer.cancel(keep);
  }
  function cancel() {
    discard();
    setRemember(undefined);
    show(undefined);
  }
  useLayoutEffect(() => {
    const file = current.current?.target ?? target;
    if (file && (job !== file.job || !items.some((i) => i.digest === file.digest && i.size === file.size)))
      cancel();
  }, [job, items, target]);

  useLayoutEffect(() => {
    function leave() {
      discard(true);
      show(undefined);
    }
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
    window.addEventListener("pagehide", leave);
    window.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", recheck);
    return () => {
      window.removeEventListener("storage", changed);
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", recheck);
      discard(true);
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
      const slot = slots?.get(digest);
      const checkpoint = slot && (slot.bytes || remember === digest) ? slot : undefined;
      const transfer = attempt?.transfer ?? createTransfer(api, job, version, item, checkpoint);
      const run = { target: file, transfer, token, paused: false };
      current.current = attempt = run;
      show({ target: file, offset });
      await transfer.run((next, phase) => {
        if (current.current !== run || run.paused) return;
        offset = next;
        show({ target: file, offset, phase });
      });
      if (current.current !== attempt) return;
      current.current = null;
      setRemember(undefined);
      show({ target: file, offset: size, message: "artifactVerified" });
    } catch (error) {
      if (current.current !== attempt) return;
      if (error instanceof DOMException && error.name === "AbortError") return cancel();
      if (attempt && interrupted(error)) {
        attempt.paused = true;
        show((prev) => ({ target: file, offset, message: "artifactInterrupted", phase: prev?.phase }));
      } else {
        discard();
        setRemember(undefined);
        show({
          target: file,
          offset: 0,
          message:
            error instanceof ArtifactCheckpointError
              ? "artifactCacheInvalid"
              : error instanceof ApiError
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
        const slot = slots?.get(item.digest);
        const saved = slot?.bytes ?? 0;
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
                    disabled={(busy && !active) || (large && !slots)}
                    onClick={(event) => {
                      if (event.detail < 2) void download(item);
                    }}
                  >
                    {tr(active ? "resume" : saved ? "artifactRestore" : state?.message && !ok ? "retry" : action)}
                  </button>
                )}
                {!active && slot && saved > 0 && (
                  <button
                    className={button}
                    disabled={!!busy}
                    onClick={() => {
                      slot.clear();
                      setRemember(undefined);
                      setOptions((value) => value && { ...value });
                      show(undefined);
                    }}
                  >
                    {tr("artifactForget")}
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
            {slot && !active && !saved && (
              <label className="flex min-h-11 basis-full items-center gap-2">
                <input
                  type="checkbox"
                  disabled={!!busy}
                  checked={remember === item.digest}
                  onChange={(event) => setRemember(event.target.checked ? item.digest : undefined)}
                />
                {tr("artifactRemember")}
              </label>
            )}
            {slot && !active && saved > 0 && (
              <p className="basis-full leading-5 text-[var(--brand)]">
                {tr("artifactSaved", tr("handoffBytes", saved.toLocaleString(locale), item.size.toLocaleString(locale)))}
              </p>
            )}
            {active && state.phase && (
              <p className="j-muted basis-full leading-5">
                {tr(state.phase === "restoring" ? "artifactRechecking" : state.phase === "saved" ? "artifactCaching" : "artifactTemporary")}
              </p>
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
