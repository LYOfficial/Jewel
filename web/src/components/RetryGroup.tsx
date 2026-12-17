// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { ApiError, type Message, useLanguage } from "../i18n";
import type { Api, Job } from "./JewelApp";
import { jobInstance } from "./WorkflowJobs";
import { uuid } from "./workflowTriggers";

type Version = { id: string; state_version: number };
type Preview = {
  expected: Version[];
  targets: (Version & { job_key: string; state: string; attempts: number; max_attempts: number; trusted: boolean })[];
};

function validPreview(data: Preview) {
  const { expected, targets } = data;
  if (!Array.isArray(expected) || expected.length < 2 || expected.length > 256 || !Array.isArray(targets)) return false;
  if (!targets.length || targets.length > expected.length) return false;
  const versions = new Map<string, number>();
  let previous = "";
  for (const row of expected) {
    if (!uuid(row?.id) || row.id <= previous) return false;
    if (!Number.isSafeInteger(row.state_version) || row.state_version < 0) return false;
    versions.set(row.id, row.state_version);
    previous = row.id;
  }
  const keys = new Set<string>();
  previous = "";
  for (const row of targets) {
    if (
      !versions.has(row?.id) ||
      row.id <= previous ||
      versions.get(row.id) !== row.state_version ||
      typeof row.job_key !== "string" ||
      !row.job_key ||
      keys.has(row.job_key) ||
      (row.state !== "failed" && row.state !== "cancelled") ||
      typeof row.trusted !== "boolean" ||
      !Number.isSafeInteger(row.attempts) ||
      row.attempts < 0 ||
      !Number.isSafeInteger(row.max_attempts) ||
      row.max_attempts < 1 ||
      row.attempts > row.max_attempts
    )
      return false;
    previous = row.id;
    keys.add(row.job_key);
  }
  return true;
}

function failure(error: unknown, fallback: Message): Message {
  if (error instanceof ApiError && error.status === 409) return "jobChanged";
  if (error instanceof ApiError && error.status === 403) return "checksForbidden";
  return fallback;
}

export default function RetryGroup({
  api,
  job,
  busy,
  setBusy,
  close,
  finish,
}: {
  api: Api;
  job: Job;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  close: () => void;
  finish: (result: Message | { state_version: number; count: number }) => void;
}) {
  const { tr, term } = useLanguage();
  const { id, state_version: version, job_key, state, attempts, max_attempts, trusted } = job;
  const url = `/api/v1/jobs/${encodeURIComponent(id)}/retry-group`;
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useState<Message>();
  useEffect(() => {
    const controller = new AbortController();
    void api<Preview>(url, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]) }, 200)
      .then((data) => {
        if (controller.signal.aborted) return;
        if (!validPreview(data)) throw new Error();
        const target = data.targets.find((j) => j.id === id);
        if (
          !target ||
          target.state_version !== version ||
          target.job_key !== job_key ||
          target.state !== state ||
          target.attempts !== attempts ||
          target.max_attempts !== max_attempts ||
          target.trusted !== !!trusted
        )
          setError("jobChanged");
        else setPreview(data);
      })
      .catch((e) => {
        if (!controller.signal.aborted) setError(failure(e, "couldNotLoadDataTryAgain"));
      });
    return () => controller.abort();
  }, [api, id, url, version, job_key, state, attempts, max_attempts, trusted]);

  async function submit() {
    if (busy || !preview) return;
    setBusy(true);
    try {
      const { queued } = await api<{ queued: Version[] }>(
        url,
        {
          method: "POST",
          body: JSON.stringify({
            expected: preview.expected.map(({ id, state_version }) => ({ id, state_version })),
            target_ids: preview.targets.map((j) => j.id),
          }),
          signal: AbortSignal.timeout(30000),
        },
        200,
      );
      if (!Array.isArray(queued) || queued.length !== preview.targets.length) throw new Error();
      const next = new Map(preview.targets.map((j) => [j.id, j.state_version + 1]));
      for (const row of queued) {
        if (!Number.isSafeInteger(row.state_version) || row.state_version !== next.get(row.id)) throw new Error();
        next.delete(row.id);
      }
      finish({ state_version: version + 1, count: queued.length });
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
        {preview && !error && (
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
