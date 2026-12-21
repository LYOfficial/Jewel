// SPDX-License-Identifier: GPL-3.0-or-later
import { useId, useLayoutEffect, useRef, useState } from "react";
import { ApiError, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, Job } from "./JewelApp";
import { Chip } from "./RunShared";
import { count, slot, text } from "./workflowTriggers";

type Attempt = {
  attempt: number;
  server_id: string;
  name: string;
  role: "worker" | "trusted";
  cross_region?: boolean;
  claimed_at: number;
  ended_at: number | null;
  state: "running" | "succeeded" | "failed" | "cancelled" | "requeued";
};
type History = Pick<Job, "run_id" | "state_version" | "attempts"> & { job_id: string; items: Attempt[] };
type Panel = Attempt[] | "loadingDetails" | "inboxExpired" | "couldNotLoadDataTryAgain";

function validHistory(data: History, job: Job) {
  if (
    data?.job_id !== job.id ||
    data.run_id !== job.run_id ||
    data.state_version !== job.state_version ||
    data.attempts !== job.attempts ||
    !count(data.state_version) ||
    !count(data.attempts) ||
    !Array.isArray(data.items) ||
    Object.keys(data).length !== 5
  )
    return false;

  // A queued retry can retain a failed or cancelled attempt. Running and
  // successful jobs, however, must agree with the last recorded assignment.
  const last = data.items.at(-1);
  if (
    last &&
    (last.server_id !== job.runner_server_id ||
      (last.state === "running") !== (job.state === "running") ||
      (last.state === "succeeded") !== (job.state === "succeeded"))
  )
    return false;

  // Jobs predating the history table may lack a prefix, including every claim.
  const missing = data.attempts - data.items.length;
  return (
    missing >= 0 &&
    data.items.every(
      (row, index) =>
        row?.attempt === missing + index + 1 &&
        (Object.hasOwn(row, "cross_region")
          ? typeof row.cross_region === "boolean" && Object.keys(row).length === 8
          : Object.keys(row).length === 7) &&
        [row.server_id, row.name].every((value) => text(value) && !!value.trim()) &&
        row.role === (job.trusted ? "trusted" : "worker") &&
        (row.state !== "succeeded" || row.attempt === data.attempts) &&
        row.claimed_at !== null &&
        slot(row.claimed_at) &&
        slot(row.ended_at) &&
        (row.state === "running"
          ? row.ended_at === null && row.attempt === data.attempts
          : ["succeeded", "failed", "cancelled", "requeued"].includes(row.state) &&
            row.ended_at !== null &&
            row.ended_at >= row.claimed_at),
    )
  );
}

export default function JobAttempts({ api, job }: { api: Api; job: Job }) {
  const { tr, term, locale } = useLanguage();
  const section = useId();
  const [panel, setPanel] = useState<Panel>();
  const active = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => active.current?.abort(), []);

  async function load() {
    active.current?.abort();
    const controller = new AbortController();
    active.current = controller;
    setPanel("loadingDetails");
    try {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
      const data = await api<History>(
        `/api/v1/jobs/${encodeURIComponent(job.id)}/attempts`,
        { signal, cache: "no-store", redirect: "error" },
        200,
      );
      signal.throwIfAborted();
      setPanel(validHistory(data, job) ? data.items : "couldNotLoadDataTryAgain");
    } catch (error) {
      if (controller.signal.aborted) return;
      const denied = error instanceof ApiError && [401, 403, 404].includes(error.status);
      setPanel(denied ? "inboxExpired" : "couldNotLoadDataTryAgain");
    } finally {
      if (active.current === controller) active.current = null;
    }
  }

  function regionLabel(cross?: boolean) {
    if (cross === undefined) return <span data-attempt-region="unknown">{tr("attemptRegionUnknown")}</span>;
    if (cross) return <span data-attempt-region="cross">{tr("attemptRegionCross")}</span>;
    return <span data-attempt-region="same">{tr("attemptRegionSame")}</span>;
  }

  function timestamp(seconds: number) {
    const date = new Date(seconds * 1000);
    const iso = date.toISOString();
    return (
      <time dateTime={iso} title={iso}>
        {date.toLocaleString(locale, { hour12: false })}
      </time>
    );
  }

  const loading = panel === "loadingDetails";
  const error = typeof panel === "string" && !loading;
  return (
    <section className="j-divider mt-2 rounded-lg border px-3 text-xs leading-5 [overflow-wrap:anywhere]">
      <button
        type="button"
        data-job-attempts-toggle
        aria-controls={section}
        aria-expanded={!!panel}
        className="flex min-h-11 w-full items-center gap-2 text-left font-semibold hover:bg-[var(--bg2)]"
        onClick={() => {
          if (!panel) return void load();
          active.current?.abort();
          setPanel(undefined);
        }}
      >
        <Icon name="chevron" size={16} className={panel ? "rotate-90" : ""} />
        {tr("workerHistory")}
      </button>
      <div id={section} data-job-attempts hidden={!panel} aria-busy={loading} className="space-y-2 pb-3">
        {panel && (
          <>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="j-muted">{tr("assignmentHint")}</p>
              <button
                type="button"
                data-job-attempts-refresh
                className="j-btn j-btn-sm min-h-11 min-w-11"
                onClick={() => void load()}
              >
                {tr(error ? "retry" : "refresh")}
              </button>
            </div>
            {typeof panel === "string" ? (
              <p role={error ? "alert" : "status"} data-job-attempts-error={error || undefined}>
                {tr(panel)}
              </p>
            ) : !job.attempts ? (
              <p role="status" data-job-attempts-empty>
                {tr("notClaimed")}
              </p>
            ) : (
              <>
                {panel.length < job.attempts && (
                  <p role="status" data-job-attempts-partial className="text-[var(--warn)]">
                    {tr("historyGap")} · {panel.length}/{job.attempts}
                  </p>
                )}
                {panel.length > 0 && <p className="j-muted">{tr("attemptRegionHint")}</p>}
                <ol aria-label={tr("workerHistory")} className="space-y-2">
                  {panel.map((row) => (
                    <li key={row.attempt} data-job-attempt={row.attempt} className="j-divider border-t pt-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <strong className="min-w-0">
                          #{row.attempt} · <bdi>{row.name}</bdi>
                        </strong>
                        {term(row.role)}
                        <Chip value={row.state} />
                        {regionLabel(row.cross_region)}
                      </div>
                      <code className="block">{row.server_id}</code>
                      <p className="j-muted flex flex-wrap gap-x-2 tabular-nums">
                        {timestamp(row.claimed_at)} → {row.ended_at === null ? "…" : timestamp(row.ended_at)}
                      </p>
                    </li>
                  ))}
                </ol>
              </>
            )}
          </>
        )}
      </div>
    </section>
  );
}
