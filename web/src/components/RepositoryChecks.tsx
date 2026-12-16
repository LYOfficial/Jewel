// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import { Chip, type Api } from "./JewelApp";

type Workflow = { path: string; matches: boolean; reason: string | null };
type Check = { path: string; instance: string; state: string; attempts: number; job_id: string; run_id: string };
type Preview = {
  source_oid: string;
  target_oid: string;
  dispatch: "closed" | "unlinked" | "forbidden" | "available" | "select_run";
  runs?: { id: string; title: string; state: string }[];
  workflow_changed?: boolean;
  discovery_pending: boolean;
  workflows: Workflow[];
  items: Check[];
};
type Props = { api: Api; id: string; source: string; target: string; locked: boolean; refreshDiff: () => void };

const active = (job: Check) => job.state === "queued" || job.state === "running";

function Instance({ name }: { name: string }) {
  const start = name.indexOf("[");
  if (start < 0 || !name.endsWith("]")) return name;
  // Reserved punctuation in values is percent-escaped in the instance key.
  const parameters = name.slice(start + 1, -1).split(",");
  return (
    <>
      {name.slice(0, start)}
      <span className="j-muted flex flex-wrap gap-x-2 text-xs font-normal leading-5">
        {parameters.map((pair) => (
          <span key={pair}>{decodeURIComponent(pair)}</span>
        ))}
      </span>
    </>
  );
}

// The parent remounts this card for every new revision pair. Refresh checks
// independently so a long-running job cannot discard a review draft.
export default function RepositoryChecks({ api, id, source, target, locked, refreshDiff }: Props) {
  const { tr, term } = useLanguage();
  const url = `/api/v1/pull-requests/${encodeURIComponent(id)}/checks`;
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useFeedback();
  const [notice, setNotice] = useFeedback();
  const [revision, refresh] = useState(0);
  const [pending, setPending] = useState("");
  const [selected, select] = useState("");
  const manual = preview?.dispatch === "select_run";
  const run = manual ? preview.runs?.find((r) => r.id === selected) : undefined;
  const [loading, setLoading] = useState(true);
  const reading = useRef<AbortController | null>(null);
  const stale = preview && (preview.source_oid !== source || preview.target_oid !== target);

  useEffect(() => {
    if (pending) return;
    const controller = new AbortController();
    reading.current = controller;
    let timer: number | undefined;
    let current: Preview | undefined;
    async function read() {
      try {
        const result = await api<Preview>(current ? `${url}?results_only=true` : url, {
          signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]),
        });
        if (controller.signal.aborted) return;
        const same = result.source_oid === source && result.target_oid === target;
        current =
          current && same && result.dispatch !== "closed"
            ? {
                ...current,
                items: result.items,
                dispatch: result.dispatch,
                discovery_pending: result.discovery_pending,
              }
            : result;
        if (current.dispatch !== "select_run") {
          delete current.runs;
          select("");
        }
        setPreview(current);
        setError(null);
        if (same && (current.discovery_pending || current.items.some(active)))
          timer = window.setTimeout(read, document.hidden ? 15000 : 3000);
      } catch (e) {
        if (controller.signal.aborted) return;
        setPreview(undefined);
        setError(asError(e));
      } finally {
        if (!controller.signal.aborted) setLoading(false);
      }
    }
    void read();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, url, revision, pending, source, target]);

  async function start(path: string) {
    if (
      pending ||
      loading ||
      locked ||
      stale ||
      !preview ||
      (preview.dispatch !== "available" && !run) ||
      preview.discovery_pending
    )
      return;
    reading.current?.abort();
    setPending(path);
    setNotice(null);
    try {
      await api(url, {
        method: "POST",
        body: JSON.stringify({ path, source_oid: source, target_oid: target, run_id: run?.id }),
        signal: AbortSignal.timeout(30000),
      });
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) setNotice("checksConflict");
      else if (e instanceof ApiError && e.status === 403) setNotice("checksForbidden");
      else setNotice(asError(e));
    } finally {
      // A lost receipt can still represent a committed batch. Read it back
      // before offering another action; never replay a POST automatically.
      setLoading(true);
      setPending("");
    }
  }

  const paths = new Map<string, Workflow | undefined>();
  const jobs = new Map<string, Check[]>();
  if (preview && !stale) {
    for (const file of preview.workflows) paths.set(file.path, file);
    for (const row of preview.items) {
      if (!paths.has(row.path)) paths.set(row.path, undefined);
      if (!jobs.has(row.path)) jobs.set(row.path, []);
      jobs.get(row.path)!.push(row);
    }
  }
  return (
    <section
      className="j-card j-repo-checks min-w-0 text-[13px] [overflow-wrap:anywhere]"
      aria-label={tr("repoChecks")}
    >
      <div className="j-card-head">
        <h2 className="flex items-center gap-2 text-sm font-semibold">
          <Icon name="play" size={17} />
          {tr("repoChecks")}
        </h2>
        <button
          className="j-btn j-btn-sm max-[820px]:min-h-11 max-[820px]:min-w-11"
          aria-label={tr("refresh")}
          title={tr("refresh")}
          disabled={loading || !!pending}
          onClick={() => {
            setLoading(true);
            setNotice(null);
            refresh((n) => n + 1);
          }}
        >
          <Icon name="rotate" size={15} />
        </button>
      </div>
      <div className="space-y-2 p-4" aria-busy={loading || !!pending}>
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
        {stale ? (
          <>
            <p role="alert" className="text-[var(--warn)]">
              {tr("branchesChangedReviewTheDiffAndApprovals")}
            </p>
            <button className="j-btn j-diff-refresh" disabled={locked} onClick={refreshDiff}>
              {tr("refreshDiff")}
            </button>
          </>
        ) : preview ? (
          <>
            <p className="j-muted text-xs leading-5">{tr("checksAdvisory", source.slice(0, 8), target.slice(0, 8))}</p>
            {preview.workflow_changed && (
              <p className="rounded-lg bg-[var(--warn-soft)] p-2 text-xs leading-5 text-[var(--warn)]">
                {tr("checksChanged")}
              </p>
            )}
            {preview.dispatch === "unlinked" && <p className="j-muted">{tr("checksUnlinked")}</p>}
            {preview.dispatch === "forbidden" && <p className="j-muted">{tr("checksForbidden")}</p>}
            {manual && preview.workflows.some((f) => f.matches && !jobs.has(f.path)) && (
              <div className="space-y-1">
                <label className="block font-semibold">
                  {tr("checkRunLabel")}
                  <select
                    className="j-input mt-1 w-full min-w-0 truncate font-normal max-[820px]:min-h-11"
                    value={run?.id ?? ""}
                    disabled={!!pending || locked || loading}
                    onChange={(e) => select(e.target.value)}
                  >
                    <option value="">{tr("chooseCheckRun")}</option>
                    {preview.runs?.map((r) => (
                      <option key={r.id} value={r.id}>
                        {r.id.slice(-8)} · {r.title} · {term(r.state)}
                      </option>
                    ))}
                  </select>
                </label>
                <p className="j-muted text-xs leading-5">{tr("checkRunHint")}</p>
              </div>
            )}
            {preview.discovery_pending && (
              <p role="status" className="flex items-center gap-2 text-xs text-[var(--brand)]">
                <Icon name="rotate" size={14} />
                {tr("discoveringChecks")}
              </p>
            )}
            {!paths.size && !preview.discovery_pending && (
              <p className="j-muted">{tr(preview.dispatch === "closed" ? "checksNoResults" : "checksEmpty")}</p>
            )}
            {Array.from(paths, ([path, file]) => {
              const rows = jobs.get(path);
              const split = path.lastIndexOf("/") + 1;
              return (
                <div key={path} className="j-divider border-t pt-3 pb-1">
                  <h3 className="font-mono text-xs leading-5">
                    <span className="j-muted">{path.slice(0, split)}</span>
                    <b>{path.slice(split)}</b>
                  </h3>
                  {rows ? (
                    <ul className="mt-1 max-h-72 overflow-y-auto">
                      {rows.map((job) => (
                        <li key={job.job_id}>
                          <a
                            title={job.instance}
                            className="flex min-h-11 items-center gap-2 rounded-lg px-1 py-1.5 hover:bg-[var(--bg2)] focus-visible:outline-offset-[-2px]"
                            href={`#/run/${encodeURIComponent(job.run_id)}?job=${encodeURIComponent(job.job_id)}`}
                          >
                            <span className="min-w-0 flex-1 font-semibold">
                              <Instance name={job.instance} />
                            </span>
                            <Chip value={job.state} pulse={active(job)} />
                            <span className="sr-only">{tr("logs")}</span>
                            <span className="text-[var(--brand)]">
                              <Icon name="terminal" size={16} />
                            </span>
                          </a>
                        </li>
                      ))}
                    </ul>
                  ) : file?.matches ? (
                    (preview.dispatch === "available" || manual) &&
                    !preview.discovery_pending && (
                      <button
                        className="j-btn j-btn-sm mt-2 text-[var(--brand)] max-[820px]:min-h-11"
                        disabled={!!pending || locked || loading || (manual && !run)}
                        onClick={() => void start(path)}
                      >
                        <Icon name="play" size={15} />
                        {tr(pending === path ? "loadingDetails" : "startCheck")}
                      </button>
                    )
                  ) : file?.reason === "event_mismatch" || file?.reason === "paths_mismatch" ? (
                    <p className="j-muted mt-1 text-xs">
                      {tr(file.reason === "event_mismatch" ? "checksEvent" : "checksPaths")}
                    </p>
                  ) : (
                    <details className="mt-1 text-xs">
                      <summary className="cursor-pointer py-2 text-[var(--warn)]">{tr("checksInvalid")}</summary>
                      <code className="j-muted whitespace-pre-wrap">{file?.reason}</code>
                    </details>
                  )}
                </div>
              );
            })}
          </>
        ) : loading ? (
          <p role="status">{tr("loadingDetails")}</p>
        ) : null}
        {!stale && notice && (
          <p role="alert" className="text-[var(--warn)]">
            {notice}
          </p>
        )}
      </div>
    </section>
  );
}
