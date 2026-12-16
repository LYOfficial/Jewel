// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { ApiError, type Message, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { jobInstance } from "./WorkflowJobs";

type Version = { id: string; state_version: number };
type Preview = {
  expected: Version[];
  targets: (Version & { job_key: string; state: string; attempts: number; max_attempts: number; trusted: boolean })[];
};

function failure(error: unknown, fallback: Message): Message {
  if (error instanceof ApiError && error.status === 409) return "jobChanged";
  if (error instanceof ApiError && error.status === 403) return "checksForbidden";
  return fallback;
}

export default function RetryGroup({
  api,
  id,
  version,
  busy,
  setBusy,
  close,
  finish,
}: {
  api: Api;
  id: string;
  version: number;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  close: () => void;
  finish: (result: Message | { state_version: number; count: number }) => void;
}) {
  const { tr, term } = useLanguage();
  const url = `/api/v1/jobs/${encodeURIComponent(id)}/retry-group`;
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useState<Message>();
  useEffect(() => {
    const controller = new AbortController();
    void api<Preview>(url, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]) })
      .then((data) => {
        if (controller.signal.aborted) return;
        if (!data.targets.some((j) => j.id === id && j.state_version === version)) setError("jobChanged");
        else setPreview(data);
      })
      .catch((e) => {
        if (!controller.signal.aborted) setError(failure(e, "couldNotLoadDataTryAgain"));
      });
    return () => controller.abort();
  }, [api, id, url, version]);

  async function submit() {
    if (busy || !preview) return;
    setBusy(true);
    try {
      const { queued } = await api<{ queued: Version[] }>(url, {
        method: "POST",
        body: JSON.stringify({ expected: preview.expected }),
        signal: AbortSignal.timeout(30000),
      });
      const receipt = queued.find((j) => j.id === id);
      if (!receipt || receipt.state_version <= version || queued.length !== preview.targets.length) throw new Error();
      finish({ state_version: receipt.state_version, count: queued.length });
    } catch (e) {
      finish(failure(e, "jobUnconfirmed"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="w-full min-w-0 rounded-lg border border-[var(--line2)] p-3" aria-label={tr("retryGroup")}>
      {error ? (
        <p role="alert">{tr(error)}</p>
      ) : !preview ? (
        <p role="status">{tr("working")}</p>
      ) : (
        <>
          <p>{tr("retryGroupHint", preview.targets.length, preview.expected.length)}</p>
          <ul className="my-2 max-h-56 overflow-auto" tabIndex={0}>
            {preview.targets.map((j) => (
              <li key={j.id} className="flex flex-wrap justify-between gap-1 py-1">
                <code className="break-all">{jobInstance(j.job_key)}</code>
                <span className="j-muted">
                  {j.trusted && `${tr("trustedWorker")} · `}
                  {term(j.state)} · {j.attempts}/{j.max_attempts}
                  {j.attempts >= j.max_attempts && ` · ${tr("attemptsExhausted")}`}
                </span>
              </li>
            ))}
          </ul>
        </>
      )}
      <div className="mt-2 flex flex-wrap gap-2">
        {preview && (
          <button
            className="j-btn j-btn-primary j-btn-sm max-[820px]:min-h-11"
            disabled={busy || preview.targets.some((j) => j.attempts >= j.max_attempts)}
            onClick={() => void submit()}
          >
            {tr("confirmRetryGroup", preview.targets.length)}
          </button>
        )}
        <button className="j-btn j-btn-sm max-[820px]:min-h-11" disabled={busy} onClick={close}>
          {tr("close")}
        </button>
      </div>
    </section>
  );
}
